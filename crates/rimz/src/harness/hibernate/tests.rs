use super::*;

fn decision_fixture() -> (tempfile::TempDir, Store, AgentState, Policy) {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("runtime")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let mut agent = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        "session".into(),
        crate::agents::AgentStatus::Idle,
        jiff::Timestamp::from_second(1_000).unwrap(),
    );
    agent.turn_ended_at = Some(agent.last_activity);
    let mut config = MachineConfig::default();
    config.agents.hibernate.enabled = Some(true);
    config.agents.hibernate.after = "3m".into();
    let policy = Policy::lenient(
        &config,
        &SeatPolicy::load(&config, None),
        &store.paths().workspace_record,
    );
    (dir, store, agent, policy)
}

fn check_common_holds(
    store: &Store,
    agent: &AgentState,
    policy: &Policy,
    focused: bool,
    now: i64,
) -> Option<Hold> {
    let reads = RuntimeReads::new(store.runtime_paths()).with_session(None, Some(store.paths()));
    common_holds(
        &reads,
        agent,
        &[],
        agent.pane.as_ref().map(|pane| &pane.pane_id),
        focused,
        policy,
        jiff::Timestamp::from_second(now).unwrap(),
        policy.after,
    )
}

fn hibernating_entry(
    kind: AgentKind,
    agent_id: AgentSessionId,
    pane_id: PaneId,
    at: jiff::Timestamp,
    reclaimed_bytes: u64,
) -> crate::store::hibernate::Entry {
    crate::store::hibernate::Entry {
        kind,
        agent_id,
        pane_id,
        since: at,
        wake_error: None,
        wake_retry: None,
        restart: None,
        reclaimed_bytes,
        stage: crate::store::hibernate::Stage::Hibernating,
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    }
}

#[test]
fn a_wake_refused_between_the_two_reads_reads_as_rest() {
    let (_dir, store, agent, _policy) = decision_fixture();
    let pane: PaneId = "tmux:%3".parse().unwrap();
    let refused = hibernating_entry(
        agent.kind,
        agent.agent_id,
        pane.clone(),
        jiff::Timestamp::from_second(1_200).unwrap(),
        0,
    );
    let (entries, pending) = read_rest_and_wake_with(
        &pane,
        || crate::store::hibernate::read(store.paths()),
        || {
            crate::store::hibernate::record(store.paths(), refused.clone()).unwrap();
            None
        },
    );
    assert_eq!(entries, [refused]);
    assert_eq!(pending, None);
}

struct TestRun(crate::store::run::RunRecord);

impl TestRun {
    fn new(
        ws: &WorkspaceId,
        kind: &AgentKind,
        root: &Path,
        status: crate::store::run::RunStatus,
    ) -> Self {
        let mut run = crate::store::run::RunRecord::new(
            ws.clone(),
            kind.clone(),
            crate::agents::PermissionMode::Auto,
            "work".into(),
            root.into(),
        );
        run.status = status;
        Self(run)
    }

    fn session(mut self) -> Self {
        self.0.lifecycle = crate::store::run::RunLifecycle::Session;
        self
    }

    fn workflow_pin(mut self) -> Self {
        self.0.workflow_step = Some(crate::store::workflow_run::Pin {
            run: crate::ids::WorkflowRunId::new(),
            step: 1,
            attempt: 1,
        });
        self
    }

    fn workflow_step(mut self, name: &str, launch_id: &str) -> Self {
        self.0.report_to = crate::store::run::ReportTo::Nobody;
        self.0.agent_name = Some(name.into());
        self.0.launch_id = Some(launch_id.into());
        self.workflow_pin()
    }

    fn kind(mut self, kind: &str) -> Self {
        self.0.kind = AgentKind::new_unchecked(kind);
        self
    }

    fn agent_id(mut self, id: impl Into<AgentSessionId>) -> Self {
        self.0.agent_id = Some(id.into());
        self
    }

    fn agent_name(mut self, name: &str) -> Self {
        self.0.agent_name = Some(name.into());
        self
    }

    fn launch_id(mut self, id: &str) -> Self {
        self.0.launch_id = Some(id.into());
        self
    }

    fn team(mut self, launch_id: &str, instance: &str) -> Self {
        self.0.team = Some(crate::store::run::TeamRun {
            launch_id: launch_id.into(),
            instance: instance.parse().unwrap(),
        });
        self
    }

    fn peer(mut self, launch_id: &str) -> Self {
        self.0.peer = Some(crate::store::run::PeerRun {
            launch_id: launch_id.into(),
            opened_by: Vec::new(),
        });
        self
    }

    fn keep(mut self) -> Self {
        self.0.keep = true;
        self
    }

    fn completed_at(mut self, secs: i64) -> Self {
        self.0.completed_at = Some(jiff::Timestamp::from_second(secs).unwrap());
        self
    }

    fn build(self) -> crate::store::run::RunRecord {
        self.0
    }
}

fn run_batch(
    store: &Store,
    project: &Path,
    batch: &HibernateBatchRequest,
    config: &MachineConfig,
    refresh: impl FnMut() -> crate::store::snapshot::Result<crate::store::snapshot::SidebarSnapshot>,
    append_assist: impl FnMut(crate::harness::assist_log::AssistRecord),
) {
    execute::run_batch_with(
        store,
        Some(project),
        batch,
        config,
        std::time::Duration::from_secs(60),
        |_, _| None,
        refresh,
        append_assist,
    )
    .unwrap();
}

fn single_batch(
    workspace_id: WorkspaceId,
    build_id: Option<&str>,
    request: HibernateHelperRequest,
) -> HibernateBatchRequest {
    HibernateBatchRequest {
        workspace_id,
        build_id: build_id.map(str::to_owned),
        requests: vec![request],
    }
}

fn make_pane_agent(
    agent: &AgentState,
    pane_id: &PaneId,
    pane_pid: u32,
) -> crate::store::snapshot::PaneAgent {
    crate::store::snapshot::PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: agent.kind.clone(),
        kind_ordinal: None,
        name: agent.name.clone(),
        name_explicit: false,
        profile: agent.profile.clone(),
        role: None,
        channel: None,
        agent_id: Some(agent.agent_id.clone()),
        pane_id: pane_id.clone(),
        pane_pid: Some(pane_pid),
        worktree_path: None,
        worktree_branch: None,
    }
}

fn live_batch_files(runtime: &crate::RuntimePaths) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(runtime.live_path("hibernate")) else {
        return vec![];
    };
    let mut paths: Vec<_> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("batch-") && name.ends_with(".json"))
        })
        .collect();
    paths.sort();
    paths
}

fn batch_fixture(
    due_count: usize,
) -> (
    tempfile::TempDir,
    PathBuf,
    Store,
    MachineConfig,
    crate::store::snapshot::SidebarSnapshot,
) {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let id = WorkspaceId::from_project_root(&project);
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let mut config = MachineConfig::default();
    config.agents.hibernate.enabled = Some(true);
    config.agents.hibernate.after = "1m".into();

    let now = jiff::Timestamp::now();
    let rested = now - std::time::Duration::from_secs(600);
    let mut agents = Vec::with_capacity(due_count);
    let mut panes = Vec::with_capacity(due_count);
    for idx in 0..due_count {
        let pane: PaneId = format!("tmux:%{}", idx + 1).parse().unwrap();
        let mut agent = AgentState::seed(
            AgentKind::new_unchecked("claude"),
            format!("fleet-{idx}").into(),
            crate::agents::AgentStatus::Idle,
            rested,
        );
        agent.turn_ended_at = Some(rested);
        agent.epoch = 1;
        agent.runtime_owner = Some(crate::pane::RuntimeOwner::new(
            crate::pane::RuntimeOwnerKind::Agent,
            format!("owner-{idx}"),
            5_000 + idx as u32,
            Some(format!("owner-{idx}")),
        ));
        let mut pane_ref = crate::pane::PaneRef::from_id(pane.clone());
        pane_ref.pane_pid = Some(1_000 + idx as u32);
        pane_ref.pane_process_start = Some(rested);
        agent.pane = Some(pane_ref);
        panes.push(make_pane_agent(&agent, &pane, 1_000 + idx as u32));
        agents.push(agent);
    }
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(id, agents, now);
    snapshot.project_root = Some(project.clone());
    *std::sync::Arc::make_mut(&mut snapshot.agent_panes) = panes;
    (dir, project, store, config, snapshot)
}

fn refresh_err() -> crate::store::snapshot::Result<crate::store::snapshot::SidebarSnapshot> {
    Err(crate::store::snapshot::SnapshotErr::Io {
        path: PathBuf::from("snapshot"),
        source: std::io::Error::other("snapshot error"),
    })
}

fn queue_idle_batches(
    snapshot: &crate::store::snapshot::SidebarSnapshot,
    store: &Store,
    config: &MachineConfig,
    build_id: &str,
) -> Vec<(String, HibernateBatchRequest)> {
    let mut queued = Vec::new();
    hibernate_idle_agents_with(
        snapshot,
        store.paths(),
        store.runtime_paths(),
        config,
        &SeatPolicy::default(),
        Some(build_id),
        |path| {
            let raw = std::fs::read_to_string(path).unwrap();
            queued.push((raw, HibernateBatchRequest::take_file(path).unwrap()));
            true
        },
        |_| {},
    );
    queued
}

#[test]
fn schedule_blockers_offer_the_built_in_defaults() {
    for after in ["invalid", "31d", "bad"] {
        let config = HibernateConfig {
            after: after.into(),
            ..Default::default()
        };
        let err = config.after().unwrap_err();
        let blocker = crate::blocker::Blocker::from(err);
        let defaults = HibernateConfig::default();
        let command = format!("rimz config set agents.hibernate.after {}", defaults.after);
        assert!(
            blocker.fixes.iter().any(|fix| {
                fix.command.as_deref() == Some(command.as_str())
                    && fix.surface == crate::blocker::Surface::Plain
            }),
            "{blocker:?}"
        );
    }
}

#[test]
fn inspect_reports_active_off_disabled_and_invalid_schedule() {
    let active = inspect(&HibernateConfig::default());
    assert!(active.enabled);
    assert!(active.active);
    assert_eq!(active.after, "6h");
    assert_eq!(active.skipped, None);

    let off = inspect(&HibernateConfig {
        after: "off".into(),
        ..Default::default()
    });
    assert!(off.enabled);
    assert!(!off.active);
    assert_eq!(off.skipped.as_deref(), Some("off"));

    let disabled = inspect(&HibernateConfig {
        enabled: Some(false),
        ..Default::default()
    });
    assert!(!disabled.enabled);
    assert!(!disabled.active);
    assert_eq!(disabled.skipped.as_deref(), Some("disabled"));

    let invalid = inspect(&HibernateConfig {
        after: "31d".into(),
        ..Default::default()
    });
    assert!(!invalid.active);
    assert!(
        invalid
            .skipped
            .as_deref()
            .is_some_and(|msg| msg.contains("agents.hibernate.after"))
    );
}

#[test]
fn focus_consumer_wakes_both_backends_and_paces_repeated_events() {
    use crate::wakeup::events::SidebarEvent;
    for raw in ["tmux:%3", "zellij:terminal_3"] {
        let pane: PaneId = raw.parse().unwrap();
        let entry = hibernating_entry(
            AgentKind::new_unchecked("claude"),
            "session".into(),
            pane.clone(),
            jiff::Timestamp::UNIX_EPOCH,
            0,
        );
        let event = SidebarEvent::FocusChanged {
            focused: vec![pane.clone()],
            unfocused: vec![],
        };
        let entries = [entry];
        let mut pacing = std::collections::HashMap::new();
        assert_eq!(
            focus_wake_targets(&event, &entries, &pacing, 10_000),
            std::slice::from_ref(&pane)
        );
        pacing.insert(pane.clone(), 8_001);
        assert!(focus_wake_targets(&event, &entries, &pacing, 10_000).is_empty());
        pacing.insert(pane.clone(), 8_000);
        assert_eq!(
            focus_wake_targets(&event, &entries, &pacing, 10_000),
            std::slice::from_ref(&pane)
        );
        assert!(focus_wake_targets(&event, &[], &pacing, 10_000).is_empty());
        let mut refused = entries.clone();
        refused[0].wake_retry = Some(crate::agents::state::WakeRetry {
            refusals: 1,
            next_at: jiff::Timestamp::from_millisecond(10_001).unwrap(),
        });
        assert!(focus_wake_targets(&event, &refused, &pacing, 10_000).is_empty());
        assert_eq!(
            focus_wake_targets(&event, &refused, &pacing, 10_001),
            std::slice::from_ref(&pane)
        );
        let unfocused = SidebarEvent::FocusChanged {
            focused: vec![],
            unfocused: vec![pane],
        };
        assert!(focus_wake_targets(&unfocused, &entries, &pacing, 10_000).is_empty());
        assert!(
            focus_wake_targets(&SidebarEvent::PanesChanged, &entries, &pacing, 10_000).is_empty()
        );
    }
}

#[test]
fn keep_warm_holds_hibernation_only_while_the_cache_can_stay_warm() {
    let (_dir, store, mut agent, _policy) = decision_fixture();
    let mut config = MachineConfig::default();
    config.agents.hibernate.after = "3m".into();
    config.agents.profiles.0.insert(
        "warm".into(),
        toml::from_str("agent = 'claude'\nkeep-warm = '2h'").unwrap(),
    );
    let policy = Policy::lenient(
        &config,
        &SeatPolicy::load(&config, None),
        &store.paths().workspace_record,
    );
    agent.profile = Some("warm".into());
    agent.turn_started_at = Some(agent.last_activity);
    agent.launch_depth = Some(1);
    assert_eq!(
        check_common_holds(&store, &agent, &policy, false, 1_180),
        Some(Hold::KeepWarm)
    );
    assert_eq!(
        check_common_holds(&store, &agent, &policy, false, 8_200),
        None
    );
}

#[test]
fn sync_waking_restarts_grace_for_a_queued_helper_and_recorded_pane() {
    for recorded in [false, true] {
        let (_dir, store, mut agent, policy) = decision_fixture();
        let pane: PaneId = "tmux:%3".parse().unwrap();
        agent.pane = Some(crate::pane::PaneRef::from_id(pane.clone()));
        drop(
            crate::disk::lock::WorkspaceLock::acquire(&store.paths().lock_path("hibernate.lock"))
                .unwrap(),
        );
        if recorded {
            crate::store::hibernate::record(
                store.paths(),
                hibernating_entry(
                    agent.kind.clone(),
                    agent.agent_id.clone(),
                    pane.clone(),
                    agent.last_activity,
                    0,
                ),
            )
            .unwrap();
        }
        let now = jiff::Timestamp::now().as_second();
        let woken = super::wake::wake_pane_with_timeout(
            store.paths(),
            store.runtime_paths(),
            &pane,
            super::WakeCause::Command,
            std::time::Duration::ZERO,
        )
        .unwrap();
        assert_eq!(
            matches!(woken, super::Woken::Resuming { .. }),
            recorded,
            "recorded={recorded}"
        );
        clear_wake_pending(store.runtime_paths(), &pane);
        assert_eq!(
            check_common_holds(&store, &agent, &policy, false, now),
            Some(Hold::WakeClock),
            "recorded={recorded}"
        );
        assert_eq!(
            check_common_holds(&store, &agent, &policy, false, now + 181),
            None
        );
    }
}

#[test]
fn pane_and_workspace_wake_stamps_hold_the_full_after() {
    for workspace in [false, true] {
        let (_dir, store, mut agent, policy) = decision_fixture();
        let pane: PaneId = "tmux:%3".parse().unwrap();
        agent.pane = Some(crate::pane::PaneRef::from_id(pane.clone()));
        crate::disk::atomic::write_temp_then_rename_cache(
            &wake_stamp_path(store.runtime_paths(), (!workspace).then_some(&pane)),
            &jiff::Timestamp::from_second(1_200).unwrap(),
        )
        .unwrap();
        assert_eq!(
            check_common_holds(&store, &agent, &policy, false, 1_379),
            Some(Hold::WakeClock)
        );
        assert_eq!(
            check_common_holds(&store, &agent, &policy, false, 1_380),
            None
        );
    }
}

#[test]
fn common_holds_enforces_focus_clock_remote_control_and_busy_rollup_terms() {
    let (_dir, store, clear, mut policy) = decision_fixture();
    assert_eq!(
        check_common_holds(&store, &clear, &policy, false, 1_180),
        None
    );
    assert_eq!(
        check_common_holds(&store, &clear, &policy, true, 1_180),
        Some(Hold::Focused)
    );
    assert_eq!(
        check_common_holds(&store, &clear, &policy, false, 1_179),
        Some(Hold::Clock)
    );
    policy.remote_control = toml::from_str("claude = true").unwrap();
    assert_eq!(
        check_common_holds(&store, &clear, &policy, false, 1_180),
        Some(Hold::RemoteControl)
    );
    policy.remote_control = RemoteControlConfig::default();

    type RollupMutation = fn(&mut AgentState);
    let cases: &[(Hold, RollupMutation)] = &[
        (Hold::Busy, |agent| {
            agent
                .background_shells
                .push(crate::agents::BackgroundShell {
                    id: "shell".into(),
                    command: None,
                    description: None,
                    started_at: agent.last_activity,
                })
        }),
        (Hold::Ended, |agent| {
            agent.ended_at = Some(agent.last_activity)
        }),
        (Hold::ProviderSubagent, |agent| {
            agent.parent_agent_id = Some("parent".into())
        }),
        (Hold::Busy, |agent| {
            agent.status = crate::agents::AgentStatus::Waiting
        }),
        (Hold::AwaitingInput, |agent| {
            agent.status = crate::agents::AgentStatus::Waiting;
            agent.waiting_since = Some(agent.last_activity);
        }),
        (Hold::Compacting, |agent| {
            agent.compacting_since = Some(agent.last_activity)
        }),
        (Hold::Busy, |agent| {
            agent.status = crate::agents::AgentStatus::Running
        }),
        (Hold::Busy, |agent| {
            agent.status = crate::agents::AgentStatus::Failed
        }),
        (Hold::Busy, |agent| {
            agent.phase = crate::agents::TurnPhase::Parked
        }),
        (Hold::BudgetPark, |agent| {
            agent.budget_park = Some(crate::agents::BudgetPark {
                cap_usd: 1.0,
                spend_usd: 1.0,
                window: crate::agents::BudgetWindow::Session,
                at: agent.last_activity,
                scope: crate::agents::BudgetScope::Agent,
                account_kind: None,
                resets_at: None,
                reset_window: None,
            })
        }),
    ];
    for (expected, mutate) in cases {
        let mut agent = clear.clone();
        mutate(&mut agent);
        assert_eq!(
            check_common_holds(&store, &agent, &policy, false, 1_180),
            Some(expected.clone())
        );
        assert_eq!(
            check_common_holds(&store, &clear, &policy, false, 1_180),
            None
        );
    }
    let mut seat = clear.clone();
    seat.team = Some("forge".into());
    assert_eq!(
        check_common_holds(&store, &seat, &policy, false, 1_180),
        None
    );
}

#[cfg(unix)]
#[test]
fn messages_wakes_and_raised_asks_hold_only_until_terminal() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::ids::AskId;
    use crate::store::message::{
        DeliveryGate, HarnessNotice, MessageRecord, MessageSender, MessageStatus,
    };
    use crate::store::raised;
    use std::os::unix::net::UnixDatagram;

    let setup = || {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let id = WorkspaceId::from_project_root(&project);
        let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
        let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
        let store = Store::open(paths, runtime).unwrap();
        let pane: PaneId = "tmux:%3".parse().unwrap();
        let transcript = dir.path().join("session.jsonl");
        std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();
        let sock_path = store.runtime_paths().wrapper_control_socket_path(&pane);
        std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
        let sock = UnixDatagram::bind(&sock_path).unwrap();
        let mut agent = AgentState::seed(
            AgentKind::new_unchecked("claude"),
            "session".into(),
            crate::agents::AgentStatus::Idle,
            jiff::Timestamp::from_second(1_000).unwrap(),
        );
        agent.turn_ended_at = Some(agent.last_activity);
        agent.worktree_path = Some(project.display().to_string());
        agent.transcript_path = Some(transcript.display().to_string());
        let observation = crate::agents::AgentLifecycleObservation::new(
            Some(agent.agent_id.clone()),
            crate::agents::LifecycleSignal::Registered,
        );
        store
            .append_event(&crate::store::event::EventEnvelope::agent_lifecycle(
                store.paths().workspace_id.clone(),
                "hibernate-test",
                "claude",
                "test",
                &observation,
            ))
            .unwrap();
        (dir, project, store, pane, sock, agent)
    };
    let cleared = Hold::ResumePreflight {
        reason: "passed debt".into(),
    };
    let config = MachineConfig::default();

    for wake in [false, true] {
        for status in [MessageStatus::Queued, MessageStatus::Delivered] {
            let (_dir, project, store, pane, _sock, agent) = setup();
            let mut message = MessageRecord::new(
                store.paths().workspace_id.clone(),
                &agent,
                "hello".into(),
                DeliveryGate::Done,
            );
            if wake {
                message = message.with_sender(MessageSender::Harness {
                    notice: HarnessNotice::Wait,
                });
            }
            message.status = status;
            store.queue_message(&message, "hibernate-test").unwrap();
            let target = HibernateTarget {
                agent: &agent,
                pane_id: &pane,
                root_pid: std::process::id(),
                focused: false,
                project_root: &project,
                label: "@agent",
                replay_refusal: Some("passed debt"),
            };
            let outcome = hibernate_agent(&store, &target, &config, false, || {
                Ok(Some((agent.clone(), false)))
            })
            .unwrap();
            let expected = if status.is_terminal() {
                cleared.clone()
            } else if wake {
                Hold::Owed(super::super::owed::OwedWake::WakeInFlight)
            } else {
                Hold::Owed(super::super::owed::OwedWake::Message)
            };
            assert_eq!(outcome, HibernateOutcome::Refused(expected));
        }
    }

    let (_dir, project, store, pane, _sock, agent) = setup();
    let now = jiff::Timestamp::now();
    raised::raise(
        store.paths(),
        raised::Entry {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            value: RaisedAsk {
                ask_id: AskId::new(),
                state: RaisedAskState::Open,
                raised_at: now,
                basis_at: now,
                opened_at: Some(now),
                raised_by: None,
                text: Some("Need input".to_owned()),
                brief: Some("Need input".to_owned()),
            },
        },
    )
    .unwrap();
    let target = HibernateTarget {
        agent: &agent,
        pane_id: &pane,
        root_pid: std::process::id(),
        focused: false,
        project_root: &project,
        label: "@agent",
        replay_refusal: Some("passed debt"),
    };
    assert_eq!(
        hibernate_agent(&store, &target, &config, false, || {
            Ok(Some((agent.clone(), false)))
        })
        .unwrap(),
        HibernateOutcome::Refused(Hold::Owed(super::super::owed::OwedWake::Ask)),
    );
    assert_eq!(
        Hold::Owed(super::super::owed::OwedWake::Ask).reason(),
        "agent has pending raised ask owed"
    );
    raised::withdraw(store.paths(), &agent.kind, &agent.agent_id, None).unwrap();
    assert_eq!(
        hibernate_agent(&store, &target, &config, false, || {
            Ok(Some((agent.clone(), false)))
        })
        .unwrap(),
        HibernateOutcome::Refused(cleared),
    );
}

#[test]
fn producer_requires_unfocused_due_pane_and_paces_without_recording() {
    let (_dir, store, agent, _policy) = decision_fixture();
    let paths = store.paths();
    let runtime = store.runtime_paths();
    let mut config = MachineConfig::default();
    config.agents.hibernate.enabled = Some(true);
    config.agents.hibernate.after = "3m".into();
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        paths.workspace_id.clone(),
        vec![agent.clone()],
        jiff::Timestamp::from_second(1_180).unwrap(),
    );
    let pane: PaneId = "tmux:%3".parse().unwrap();
    std::sync::Arc::make_mut(&mut snapshot.agent_panes).push(make_pane_agent(&agent, &pane, 42));
    let spawned = |snapshot: &crate::store::snapshot::SidebarSnapshot| {
        let mut batches = Vec::new();
        hibernate_idle_agents_with(
            snapshot,
            paths,
            runtime,
            &config,
            &SeatPolicy::default(),
            Some("build-1"),
            |path| {
                batches.push(HibernateBatchRequest::take_file(path).unwrap());
                assert!(!path.exists(), "take_file must unlink the request file");
                true
            },
            |_| {},
        );
        batches
    };
    crate::disk::atomic::write_temp_then_rename_cache(
        &wake_stamp_path(runtime, Some(&pane)),
        &jiff::Timestamp::from_second(1_005).unwrap(),
    )
    .unwrap();
    assert!(spawned(&snapshot).is_empty());
    assert!(!verdicts_path(runtime).exists());
    snapshot.now = jiff::Timestamp::from_second(1_184).unwrap();
    assert!(spawned(&snapshot).is_empty());
    assert!(!verdicts_path(runtime).exists());
    snapshot.now = jiff::Timestamp::from_second(1_185).unwrap();
    let batches = spawned(&snapshot);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].requests.len(), 1);
    assert!(
        !verdicts_path(runtime).exists(),
        "producer must write no verdict file"
    );
    snapshot.now = jiff::Timestamp::from_second(1_230).unwrap();
    snapshot.focused_pane = Some(pane.clone());
    assert!(spawned(&snapshot).is_empty());
    snapshot.focused_pane = None;
    let batches = spawned(&snapshot);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].requests.len(), 1);
    assert_eq!(batches[0].requests[0].pane_id, pane);
    assert_eq!(batches[0].requests[0].root_pid, 42);
    let mut failed_path = None;
    hibernate_idle_agents_with(
        &snapshot,
        paths,
        runtime,
        &config,
        &SeatPolicy::default(),
        Some("build-1"),
        |request_path| {
            failed_path = Some(request_path.to_path_buf());
            false
        },
        |_| {},
    );
    assert!(
        !failed_path.expect("spawn attempted").exists(),
        "spawn failure must unlink the request file"
    );
    assert!(crate::store::hibernate::read(paths).is_empty());
    assert!(
        !verdicts_path(runtime).exists(),
        "producer must never write a verdict file"
    );
    crate::store::hibernate::record(
        paths,
        hibernating_entry(agent.kind, agent.agent_id, pane, snapshot.now, 300),
    )
    .unwrap();
    snapshot.now = jiff::Timestamp::from_second(3_040).unwrap();
    assert!(
        spawned(&snapshot).is_empty(),
        "an already hibernating agent must not be re-queued"
    );
}

#[test]
fn producer_repairs_lost_focus_events_and_focus_during_hibernate() {
    for raw in ["tmux:%3", "zellij:terminal_3"] {
        let (_dir, store, agent, _policy) = decision_fixture();
        let mut config = MachineConfig::default();
        config.agents.hibernate.enabled = Some(true);
        let pane: PaneId = raw.parse().unwrap();
        let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
            store.paths().workspace_id.clone(),
            vec![agent.clone()],
            jiff::Timestamp::from_second(1_180).unwrap(),
        );
        snapshot.focused_pane = Some(pane.clone());
        let mut wakes = Vec::new();
        let mut produce = |snapshot: &crate::store::snapshot::SidebarSnapshot| {
            hibernate_idle_agents_with(
                snapshot,
                store.paths(),
                store.runtime_paths(),
                &config,
                &SeatPolicy::default(),
                Some("build-1"),
                |_| panic!("focused pane must not hibernate"),
                |pane| wakes.push(pane.clone()),
            );
        };
        produce(&snapshot);
        crate::store::hibernate::record(
            store.paths(),
            hibernating_entry(agent.kind, agent.agent_id, pane.clone(), snapshot.now, 0),
        )
        .unwrap();
        produce(&snapshot);
        produce(&snapshot);
        snapshot.now = jiff::Timestamp::from_second(1_181).unwrap();
        produce(&snapshot);
        snapshot.now = jiff::Timestamp::from_second(1_182).unwrap();
        produce(&snapshot);
        config.agents.hibernate.enabled = Some(false);
        snapshot.now = jiff::Timestamp::from_second(1_184).unwrap();
        hibernate_idle_agents_with(
            &snapshot,
            store.paths(),
            store.runtime_paths(),
            &config,
            &SeatPolicy::default(),
            Some("build-1"),
            |_| panic!("disabled hibernation must not hibernate"),
            |pane| wakes.push(pane.clone()),
        );
        assert_eq!(
            wakes,
            [pane.clone(), pane.clone(), pane.clone()],
            "pulled focus repairs missing events and late records every two seconds"
        );
        snapshot.focused_pane = None;
        snapshot.now = jiff::Timestamp::from_second(1_185).unwrap();
        hibernate_idle_agents_with(
            &snapshot,
            store.paths(),
            store.runtime_paths(),
            &config,
            &SeatPolicy::default(),
            Some("build-1"),
            |_| panic!("disabled"),
            |_| panic!("unfocused pane needs no wake"),
        );
    }
}

#[test]
fn record_projection_clears_stale_state_and_preserves_real_status() {
    let (_dir, store, agent, _config) = decision_fixture();
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        store.paths().workspace_id.clone(),
        vec![agent.clone()],
        agent.last_activity,
    );
    crate::store::hibernate::record(
        store.paths(),
        hibernating_entry(
            agent.kind.clone(),
            agent.agent_id.clone(),
            "tmux:%3".parse().unwrap(),
            agent.last_activity,
            200,
        ),
    )
    .unwrap();
    project_hibernation(&mut snapshot, store.paths(), store.runtime_paths());
    assert_eq!(
        snapshot.agents[0].effective_status(snapshot.now),
        crate::agents::AgentStatus::Idle
    );
    assert_eq!(
        snapshot.agents[0]
            .hibernation
            .as_ref()
            .unwrap()
            .reclaimed_bytes,
        200
    );
    std::sync::Arc::make_mut(&mut snapshot.agents)[0].status = crate::agents::AgentStatus::Running;
    project_hibernation(&mut snapshot, store.paths(), store.runtime_paths());
    assert_eq!(
        snapshot.agents[0].effective_status(snapshot.now),
        crate::agents::AgentStatus::Running
    );
    crate::store::hibernate::withdraw(store.paths(), &agent.kind, &agent.agent_id).unwrap();
    project_hibernation(&mut snapshot, store.paths(), store.runtime_paths());
    assert!(snapshot.agents[0].hibernation.is_none());
}

#[test]
fn hibernation_entry_joins_only_open_agents_of_the_same_kind_and_session() {
    let (_dir, _store, agent, _config) = decision_fixture();
    let entries = [hibernating_entry(
        agent.kind.clone(),
        agent.agent_id.clone(),
        "tmux:%3".parse().unwrap(),
        agent.last_activity,
        200,
    )];
    let mut ended = agent.clone();
    ended.ended_at = Some(agent.last_activity);
    let mut other_kind = agent.clone();
    other_kind.kind = AgentKind::new_unchecked("codex");
    let mut other_id = agent.clone();
    other_id.agent_id = "different".into();
    assert_eq!(
        [&agent, &ended, &other_kind, &other_id]
            .map(|row| hibernation_entry(row, &entries).is_some()),
        [true, false, false, false]
    );
}

#[test]
fn project_hibernation_marks_stopping_as_transition_and_hibernating_settled() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
    let stopping_since = jiff::Timestamp::from_second(1_000).unwrap();
    let hibernating_since = jiff::Timestamp::from_second(2_000).unwrap();
    let make_agent = |sess: &str| {
        AgentState::seed(
            AgentKind::new_unchecked("claude"),
            sess.into(),
            crate::agents::AgentStatus::Idle,
            stopping_since,
        )
    };
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        id,
        vec![make_agent("stopping"), make_agent("hibernating")],
        hibernating_since,
    );
    for (sess, stage, since) in [
        (
            "stopping",
            crate::store::hibernate::Stage::Stopping,
            stopping_since,
        ),
        (
            "hibernating",
            crate::store::hibernate::Stage::Hibernating,
            hibernating_since,
        ),
    ] {
        crate::store::hibernate::record(
            &paths,
            crate::store::hibernate::Entry {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: sess.into(),
                pane_id: format!("tmux:%{sess}").parse().unwrap(),
                since,
                reclaimed_bytes: 4096,
                wake_error: None,
                wake_retry: None,
                restart: None,
                stage,
                wrapper_pid: Some(std::process::id()),
                wrapper_start: None,
            },
        )
        .unwrap();
    }
    project_hibernation(&mut snapshot, &paths, &runtime);
    let agent_by_id = |sess: &str| {
        snapshot
            .agents
            .iter()
            .find(|a| a.agent_id.as_str() == sess)
            .unwrap()
    };
    let stopping = agent_by_id("stopping");
    let hibernating = agent_by_id("hibernating");
    assert!(stopping.hibernation_transition);
    assert!(!hibernating.hibernation_transition);
    assert_eq!(stopping.hibernation.as_ref().unwrap().since, stopping_since);
    assert_eq!(
        hibernating.hibernation.as_ref().unwrap().since,
        hibernating_since
    );
    assert_eq!(
        hibernating.hibernation.as_ref().unwrap().reclaimed_bytes,
        4096
    );
    assert!(stopping.is_hibernating());
    assert!(hibernating.is_hibernating());
}

#[cfg(unix)]
#[test]
fn hibernate_eligibility_enforces_every_hold_and_resumability_refusal() {
    use std::os::unix::net::UnixDatagram;

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let id = WorkspaceId::from_project_root(&project);
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let pane: PaneId = "tmux:%9".parse().unwrap();
    let transcript = dir.path().join("session.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();

    let mut config = MachineConfig::default();
    config.agents.hibernate.enabled = Some(true);

    let sock_path = store.runtime_paths().wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let sock = UnixDatagram::bind(&sock_path).unwrap();
    sock.set_nonblocking(true).unwrap();

    let mut base = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        "native-session-1".into(),
        crate::agents::AgentStatus::Idle,
        jiff::Timestamp::from_second(1_000).unwrap(),
    );
    base.turn_ended_at = Some(base.last_activity);
    base.worktree_path = Some(project.display().to_string());
    base.transcript_path = Some(transcript.display().to_string());

    let check = |agent: &AgentState,
                 cfg: &MachineConfig,
                 focused: bool,
                 pane: &PaneId,
                 replay_refusal: Option<&str>| {
        let target = HibernateTarget {
            agent,
            pane_id: pane,
            root_pid: std::process::id(),
            focused,
            project_root: &project,
            label: "@agent",
            replay_refusal,
        };
        let outcome = hibernate_agent(&store, &target, cfg, false, || {
            Ok(Some((agent.clone(), focused)))
        })
        .unwrap();
        match outcome {
            HibernateOutcome::Refused(hold) => {
                assert!(
                    !hold.reason().is_empty(),
                    "every refusal must name its reason: {hold:?}"
                );
                hold
            }
            HibernateOutcome::Entered { reclaimed_bytes } => {
                panic!("expected refusal, got Entered({reclaimed_bytes})")
            }
        }
    };

    let mut disabled = config.clone();
    disabled.agents.hibernate.enabled = Some(false);
    assert_eq!(check(&base, &disabled, false, &pane, None), Hold::Disabled);

    let mut busy = base.clone();
    busy.status = crate::agents::AgentStatus::Running;
    assert_eq!(check(&busy, &config, false, &pane, None), Hold::Busy);

    assert_eq!(check(&base, &config, true, &pane, None), Hold::Focused);

    let mut parked = crate::harness::budget::BudgetLedger::new("4".parse().unwrap());
    parked.parked = Some(crate::harness::budget::BudgetParkStamp {
        at_cost: 5.0,
        at: base.last_activity,
    });
    parked.last_interrupt_at = Some(base.last_activity);
    crate::harness::budget::write_ledger(
        store.runtime_paths(),
        &base.kind,
        &base.agent_id,
        &parked,
    )
    .unwrap();
    assert!(base.budget_park.is_none());
    assert_eq!(check(&base, &config, false, &pane, None), Hold::BudgetPark);
    crate::harness::budget::remove_ledger(store.runtime_paths(), &base.kind, &base.agent_id)
        .unwrap();

    let no_sock_pane: PaneId = "tmux:%99".parse().unwrap();
    assert_eq!(
        check(&base, &config, false, &no_sock_pane, None),
        Hold::NoWrapper
    );

    let mut provisional = base.clone();
    provisional.agent_id = "launch_abc123".into();
    assert_eq!(
        check(&provisional, &config, false, &pane, None),
        Hold::ProvisionalSession
    );

    let mut unresumable = base.clone();
    unresumable.kind = AgentKind::new_unchecked("antigravity");
    unresumable.agent_id = "-dash-led".into();
    assert_eq!(
        check(&unresumable, &config, false, &pane, None),
        Hold::NotResumable
    );
    let mut unknown_kind = base.clone();
    unknown_kind.kind = AgentKind::new_unchecked("no-such-provider");
    assert_eq!(
        check(&unknown_kind, &config, false, &pane, None),
        Hold::NotResumable
    );

    let mut no_turn = base.clone();
    no_turn.turn_ended_at = None;
    assert_eq!(
        check(&no_turn, &config, false, &pane, Some("passed no-turn")),
        Hold::ResumePreflight {
            reason: "passed no-turn".into()
        },
        "an agent without a completed turn must pass holds when its saved conversation exists"
    );
    let mut no_turn_missing_transcript = no_turn;
    no_turn_missing_transcript.transcript_path = Some(
        dir.path()
            .join("missing-no-turn.jsonl")
            .display()
            .to_string(),
    );
    assert!(matches!(
        check(&no_turn_missing_transcript, &config, false, &pane, None),
        Hold::ResumePreflight { .. }
    ));

    let mut subagent = base.clone();
    subagent.parent_agent_id = Some("parent-sess".into());
    assert_eq!(
        check(&subagent, &config, false, &pane, None),
        Hold::ProviderSubagent
    );
    let mut child = base.clone();
    child.parent_agent_id = Some("parent-sess".into());
    child.launch_depth = Some(1);
    assert_eq!(
        check(&child, &config, false, &pane, None),
        Hold::LaunchedChild
    );

    for (kind_name, flag) in [
        ("pi", "--no-session"),
        ("omp", "--no-session"),
        ("muse", "--no-session-log"),
    ] {
        let adapter = crate::agents::find_definition(kind_name).expect("adapter");
        assert!(
            adapter.spec().launch.no_session_flags.contains(&flag),
            "{kind_name} must declare {flag} in LaunchSpec::no_session_flags"
        );
        let argv = |tokens: &[&str]| tokens.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            execute::session_persistence_hold_from_argv(kind_name, Some(&argv(&[kind_name, flag]))),
            Some(Hold::SessionPersistenceDisabled { flag: flag.into() })
        );
        assert_eq!(
            execute::session_persistence_hold_from_argv(
                kind_name,
                Some(&argv(&[
                    "systemd-run",
                    "--user",
                    "--scope",
                    "--",
                    "bwrap",
                    "--ro-bind",
                    "/",
                    "/",
                    "--",
                    "env",
                    "FOO=1",
                    kind_name,
                    &format!("{flag}=true"),
                ])),
            ),
            Some(Hold::SessionPersistenceDisabled { flag: flag.into() })
        );
        assert_eq!(
            execute::session_persistence_hold_from_argv(
                kind_name,
                Some(&argv(&[kind_name, "--", flag])),
            ),
            None
        );
        assert_eq!(
            execute::session_persistence_hold_from_argv(
                kind_name,
                Some(&argv(&[kind_name, "--model", "opus"])),
            ),
            None
        );
        assert!(matches!(
            execute::session_persistence_hold_from_argv(kind_name, None),
            Some(Hold::ResumePreflight { .. })
        ));
        let mut eph = base.clone();
        eph.kind = AgentKind::new_unchecked(kind_name);
        assert!(matches!(
            check(&eph, &config, false, &pane, None),
            Hold::ResumePreflight { .. }
        ));
    }
    assert_eq!(
        execute::session_persistence_hold_from_argv("claude", None),
        None
    );

    let mut missing_cwd = base.clone();
    missing_cwd.worktree_path = Some(dir.path().join("gone").display().to_string());
    assert!(matches!(
        check(&missing_cwd, &config, false, &pane, None),
        Hold::ResumePreflight { .. }
    ));

    let mut missing_session = base.clone();
    missing_session.transcript_path = Some(dir.path().join("missing.jsonl").display().to_string());
    assert!(matches!(
        check(&missing_session, &config, false, &pane, None),
        Hold::ResumePreflight { .. }
    ));

    crate::store::hibernate::record(
        store.paths(),
        hibernating_entry(
            base.kind.clone(),
            base.agent_id.clone(),
            pane.clone(),
            base.last_activity,
            0,
        ),
    )
    .unwrap();
    assert_eq!(
        check(&base, &config, false, &pane, None),
        Hold::AlreadyHibernating
    );
    crate::store::hibernate::withdraw(store.paths(), &base.kind, &base.agent_id).unwrap();

    std::fs::write(&store.paths().hibernation, "broken").unwrap();
    let target = HibernateTarget {
        agent: &base,
        pane_id: &pane,
        root_pid: std::process::id(),
        focused: false,
        project_root: &project,
        label: "@agent",
        replay_refusal: None,
    };
    let unreadable = hibernate_agent(&store, &target, &config, false, || {
        Ok(Some((base.clone(), false)))
    });
    assert!(unreadable.is_err(), "{unreadable:?}");
    assert!(
        sock.recv(&mut [0u8; 8]).is_err(),
        "an unreadable record must refuse before the provider is told to stop"
    );
    std::fs::remove_file(&store.paths().hibernation).unwrap();

    store
        .queue_message(
            &crate::store::message::MessageRecord::new(
                store.paths().workspace_id.clone(),
                &base,
                "hello".to_owned(),
                crate::store::message::DeliveryGate::Done,
            ),
            "rimz-test",
        )
        .unwrap();
    assert_eq!(check(&base, &config, false, &pane, None), Hold::Message);

    use crate::store::run::RunStatus;
    let mut other = base.clone();
    other.agent_id = "native-session-2".into();
    let run2 = TestRun::new(
        &store.paths().workspace_id,
        &other.kind,
        &project,
        RunStatus::Completed,
    )
    .agent_id(other.agent_id.clone())
    .keep()
    .build();
    crate::harness::run::create(store.paths(), &run2).unwrap();
    assert_eq!(
        check(&other, &config, false, &pane, None),
        Hold::SupervisedRun
    );

    type HibernateRunBuilder =
        fn(&mut AgentState, &Path, &WorkspaceId) -> Vec<crate::store::run::RunRecord>;
    let cleared = Hold::ResumePreflight {
        reason: "passed run holds".to_owned(),
    };
    let run_cases: [(&str, HibernateRunBuilder, Hold); 11] = [
        (
            "open_session_bound",
            |agent, root, ws| {
                agent.name = Some("step".into());
                agent.launch_id = Some("launch_step".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .session()
                        .workflow_step("step", "launch_step")
                        .agent_id(agent.agent_id.clone())
                        .build(),
                ]
            },
            Hold::SupervisedRun,
        ),
        (
            "open_session_launch_id_only",
            |agent, root, ws| {
                agent.name = Some("step".into());
                agent.launch_id = Some("launch_step".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Pending)
                        .session()
                        .workflow_step("step", "launch_step")
                        .build(),
                ]
            },
            Hold::SupervisedRun,
        ),
        (
            "open_session_rebound_cross_kind",
            |agent, root, ws| {
                agent.name = Some("step".into());
                agent.launch_id = Some("launch_step".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .kind("codex")
                        .session()
                        .launch_id("launch_step")
                        .agent_id("prior-session")
                        .build(),
                ]
            },
            Hold::SupervisedRun,
        ),
        (
            "open_session_team_launch_id",
            |agent, root, ws| {
                agent.launch_id = Some("launch_team".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .session()
                        .team("launch_team", "forge#feat-b")
                        .build(),
                ]
            },
            Hold::SupervisedRun,
        ),
        (
            "open_session_peer_launch_id",
            |agent, root, ws| {
                agent.launch_id = Some("launch_peer".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .session()
                        .peer("launch_peer")
                        .build(),
                ]
            },
            Hold::SupervisedRun,
        ),
        (
            "open_turn_run",
            |agent, root, ws| {
                agent.launch_id = Some("launch_turn".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .launch_id("launch_turn")
                        .agent_id(agent.agent_id.clone())
                        .build(),
                ]
            },
            Hold::OpenRun,
        ),
        (
            "open_turn_and_open_session",
            |agent, root, ws| {
                agent.launch_id = Some("launch_both".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .session()
                        .launch_id("launch_both")
                        .build(),
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .peer("launch_both")
                        .build(),
                ]
            },
            Hold::OpenRun,
        ),
        (
            "terminal_kept_stamped_launch_id",
            |agent, root, ws| {
                agent.launch_id = Some("launch_kept".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Completed)
                        .launch_id("launch_kept")
                        .agent_id("prior-session")
                        .keep()
                        .build(),
                ]
            },
            Hold::SupervisedRun,
        ),
        (
            "terminal_session_unkept",
            |agent, root, ws| {
                agent.launch_id = Some("launch_done".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Completed)
                        .session()
                        .launch_id("launch_done")
                        .agent_id(agent.agent_id.clone())
                        .build(),
                ]
            },
            cleared.clone(),
        ),
        (
            "open_session_other_launch_namesake",
            |agent, root, ws| {
                agent.name = Some("step".into());
                agent.launch_id = Some("launch_mine".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .session()
                        .launch_id("launch_other")
                        .agent_name("step")
                        .build(),
                ]
            },
            cleared.clone(),
        ),
        (
            "terminal_kept_unstamped_earlier_namesake",
            |agent, root, ws| {
                agent.name = Some("step".into());
                agent.registered_at = Some(jiff::Timestamp::from_second(1_000).unwrap());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Completed)
                        .agent_id("earlier-session")
                        .agent_name("step")
                        .completed_at(900)
                        .keep()
                        .build(),
                ]
            },
            cleared,
        ),
    ];

    let mut actual_runs = Vec::new();
    let mut expected_runs = Vec::new();
    for (name, build_runs, want) in run_cases {
        let case_dir = tempfile::tempdir().unwrap();
        let case_project = case_dir.path().join("project");
        std::fs::create_dir_all(&case_project).unwrap();
        let case_id = WorkspaceId::from_project_root(&case_project);
        let case_paths =
            crate::StatePaths::under(case_id.clone(), &case_dir.path().join("state")).unwrap();
        let case_runtime =
            crate::RuntimePaths::under(case_id.clone(), &case_dir.path().join("rt")).unwrap();
        let case_store = Store::open(case_paths, case_runtime).unwrap();
        let case_transcript = case_dir.path().join("session.jsonl");
        std::fs::write(&case_transcript, "{\"type\":\"turn\"}\n").unwrap();
        let case_sock_path = case_store
            .runtime_paths()
            .wrapper_control_socket_path(&pane);
        std::fs::create_dir_all(case_sock_path.parent().unwrap()).unwrap();
        let _case_sock = UnixDatagram::bind(&case_sock_path).unwrap();

        let mut agent = AgentState::seed(
            AgentKind::new_unchecked("claude"),
            "native-run-case".into(),
            crate::agents::AgentStatus::Idle,
            jiff::Timestamp::from_second(1_000).unwrap(),
        );
        agent.turn_ended_at = Some(agent.last_activity);
        agent.worktree_path = Some(case_project.display().to_string());
        agent.transcript_path = Some(case_transcript.display().to_string());
        for run in build_runs(&mut agent, &case_project, &case_id) {
            crate::harness::run::create(case_store.paths(), &run).unwrap();
        }
        let target = HibernateTarget {
            agent: &agent,
            pane_id: &pane,
            root_pid: std::process::id(),
            focused: false,
            project_root: &case_project,
            label: "@agent",
            replay_refusal: Some("passed run holds"),
        };
        let outcome = hibernate_agent(&case_store, &target, &config, false, || {
            Ok(Some((agent.clone(), false)))
        })
        .unwrap();
        let got = match outcome {
            HibernateOutcome::Refused(hold) => hold,
            HibernateOutcome::Entered { reclaimed_bytes } => {
                panic!("{name}: expected refusal, got Entered({reclaimed_bytes})")
            }
        };
        actual_runs.push((name, got));
        expected_runs.push((name, want));
    }
    assert_eq!(actual_runs, expected_runs);
}

#[cfg(unix)]
#[test]
fn automatic_hibernation_via_run_batch_enforces_after_and_appends_assist() {
    use crate::harness::assist_log::Assist;
    use crate::store::hibernate::Stage;
    use std::os::unix::net::UnixDatagram;

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let id = WorkspaceId::from_project_root(&project);
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime.clone()).unwrap();
    let pane: PaneId = "tmux:%7".parse().unwrap();
    let transcript = dir.path().join("session.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();

    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let sock = UnixDatagram::bind(&sock_path).unwrap();
    sock.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();

    let now = jiff::Timestamp::now();
    let rested_recent = now - std::time::Duration::from_secs(60);
    let rested_long = now - std::time::Duration::from_secs(7 * 3600);

    let make_agent = |rested: jiff::Timestamp| {
        let mut agent = AgentState::seed(
            AgentKind::new_unchecked("claude"),
            "native-auto-hibernate".into(),
            crate::agents::AgentStatus::Idle,
            rested,
        );
        agent.turn_ended_at = Some(rested);
        agent.worktree_path = Some(project.display().to_string());
        agent.transcript_path = Some(transcript.display().to_string());
        agent
    };
    let make_snapshot = |agent: &AgentState| {
        let mut snap = crate::store::snapshot::SidebarSnapshot::build_with_agents(
            id.clone(),
            vec![agent.clone()],
            now,
        );
        snap.project_root = Some(project.clone());
        std::sync::Arc::make_mut(&mut snap.agent_panes).push(make_pane_agent(
            agent,
            &pane,
            std::process::id(),
        ));
        snap
    };

    let request = HibernateHelperRequest {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "native-auto-hibernate".into(),
        pane_id: pane.clone(),
        root_pid: std::process::id(),
        planned_past: None,
    };
    let batch = single_batch(id.clone(), crate::build_id::current(), request.clone());

    let mut config = MachineConfig::default();
    config.agents.hibernate.after = "6h".into();

    let recent_agent = make_agent(rested_recent);
    let recent_snap = make_snapshot(&recent_agent);
    let mut assists = Vec::new();
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(recent_snap.clone()),
        |record| assists.push(record),
    );
    assert!(assists.is_empty());
    assert!(crate::store::hibernate::read(&paths).is_empty());
    assert!(matches!(
        read_verdicts(&runtime).get(&request.kind, &request.agent_id),
        Some(StageVerdict {
            class: VerdictClass::Transient { .. },
            ..
        })
    ));
    let _ = std::fs::remove_file(verdicts_path(&runtime));

    let mut off_cfg = config.clone();
    off_cfg.agents.hibernate.after = "off".into();
    let due_agent = make_agent(rested_long);
    let due_snap = make_snapshot(&due_agent);
    run_batch(
        &store,
        &project,
        &batch,
        &off_cfg,
        || Ok(due_snap.clone()),
        |record| assists.push(record),
    );
    assert!(assists.is_empty());
    assert!(crate::store::hibernate::read(&paths).is_empty());
    let _ = std::fs::remove_file(verdicts_path(&runtime));

    let responder_paths = paths.clone();
    let responder = std::thread::spawn(move || {
        let mut buf = [0u8; 4];
        let (len, _) = sock.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..len], b"u");
        let mut entry = crate::store::hibernate::read(&responder_paths)
            .into_iter()
            .next()
            .expect("stopping entry present");
        assert_eq!(entry.stage, Stage::Stopping);
        entry.stage = Stage::Hibernating;
        entry.since = jiff::Timestamp::now();
        entry.reclaimed_bytes = 8192;
        entry.wrapper_pid = Some(std::process::id());
        crate::store::hibernate::record(&responder_paths, entry).unwrap();
    });

    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(due_snap.clone()),
        |record| assists.push(record),
    );
    responder.join().unwrap();

    let entries = crate::store::hibernate::read(&paths);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].stage, Stage::Hibernating);
    assert_eq!(entries[0].reclaimed_bytes, 8192);

    assert_eq!(assists.len(), 1, "{assists:?}");
    match &assists[0].assist {
        Assist::Hibernate {
            legacy_stage,
            hibernated,
            reclaimed_bytes,
            hold,
            error,
            ..
        } => {
            assert!(!legacy_stage);
            assert!(*hibernated);
            assert_eq!(*reclaimed_bytes, Some(8192));
            assert_eq!(*hold, None);
            assert_eq!(*error, None);
        }
        other => panic!("expected Assist::Hibernate, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn automatic_hibernation_honors_trusted_room_keep_warm_for_linked_worktree_and_refuses_without_root()
 {
    use crate::store::hibernate::Stage;
    use std::os::unix::net::UnixDatagram;

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    let linked_worktree = dir.path().join("linked-worktree");
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::write(
        home.join("agents/claude.md"),
        "---\ndescription: claude base\ntools: [Read]\n---\nclaude house.\n",
    )
    .unwrap();
    std::fs::create_dir_all(project.join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(&linked_worktree).unwrap();
    std::fs::write(
        project.join(".rimz/agents/warm.md"),
        "---\ndescription: Warm\nharness: claude\nkeep-warm: 2h\n---\n",
    )
    .unwrap();
    let report = crate::trust::grant(&project).expect("grant trust on room project root");
    assert!(
        report
            .items
            .iter()
            .all(|item| item.state == crate::trust::ItemState::Granted)
    );

    let id = WorkspaceId::from_project_root(&project);
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime.clone()).unwrap();
    let resolved = crate::workspace::ResolvedWorkspace {
        workspace_id: id.clone(),
        session_name: "rimz-linked-wt".into(),
        project_root: project.clone(),
        cwd_project_root: None,
        worktree_root: project.clone(),
        worktree_branch: None,
        root_class: crate::workspace::RootClass::Repo,
        mux_hint: None,
    };
    crate::workspace::record::write(
        &paths,
        &crate::workspace::record::WorkspaceRecord::from_resolved(&resolved),
    )
    .unwrap();

    let pane: PaneId = "tmux:%9".parse().unwrap();
    let transcript = dir.path().join("session.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();
    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let sock = UnixDatagram::bind(&sock_path).unwrap();
    sock.set_read_timeout(Some(std::time::Duration::from_millis(300)))
        .unwrap();

    let now = jiff::Timestamp::now();
    let rested = now - std::time::Duration::from_secs(180);
    let mut agent = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        "native-warm-wt".into(),
        crate::agents::AgentStatus::Idle,
        rested,
    );
    agent.turn_started_at = Some(rested);
    agent.turn_ended_at = Some(rested);
    agent.profile = Some("~warm".into());
    agent.worktree_path = Some(linked_worktree.display().to_string());
    agent.transcript_path = Some(transcript.display().to_string());

    let mut snap = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        id.clone(),
        vec![agent.clone()],
        now,
    );
    snap.project_root = None;
    let mut pane_agent = make_pane_agent(&agent, &pane, std::process::id());
    pane_agent.worktree_path = Some(linked_worktree.display().to_string());
    std::sync::Arc::make_mut(&mut snap.agent_panes).push(pane_agent);

    let batch = single_batch(
        id,
        crate::build_id::current(),
        HibernateHelperRequest {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: pane.clone(),
            root_pid: std::process::id(),
            planned_past: None,
        },
    );

    let mut config =
        MachineConfig::parse_text(&home.join("config.toml"), "", &home).expect("parse machine cfg");
    config.agents.hibernate.after = "2m".into();

    let room_seat = SeatPolicy::load(&config, Some(&project));
    assert!(
        room_seat
            .holding(&agent, &[], &config.harness, now)
            .is_some()
    );
    assert!(
        SeatPolicy::load(&config, Some(&linked_worktree))
            .holding(&agent, &[], &config.harness, now)
            .is_none()
    );

    let responder_paths = paths.clone();
    let responder = std::thread::spawn(move || {
        let mut buf = [0u8; 4];
        if let Ok((len, _)) = sock.recv_from(&mut buf)
            && &buf[..len] == b"u"
            && let Some(mut entry) = crate::store::hibernate::read(&responder_paths)
                .into_iter()
                .next()
        {
            entry.stage = Stage::Hibernating;
            entry.since = jiff::Timestamp::now();
            entry.wrapper_pid = Some(std::process::id());
            let _ = crate::store::hibernate::record(&responder_paths, entry);
        }
    });

    let mut assists = Vec::new();
    execute::run_batch_with(
        &store,
        None,
        &batch,
        &config,
        std::time::Duration::from_secs(60),
        |_, _| None,
        || Ok(snap.clone()),
        |record| assists.push(record),
    )
    .unwrap();
    responder.join().unwrap();

    assert!(
        crate::store::hibernate::read(&paths).is_empty(),
        "trusted room project root's keep-warm policy must hold automatic hibernation for a linked-worktree agent"
    );
    assert!(assists.is_empty());

    std::fs::remove_file(&paths.workspace_record).unwrap();
    let mut no_warm_agent = agent;
    no_warm_agent.profile = None;
    let mut no_warm_snap = snap;
    std::sync::Arc::make_mut(&mut no_warm_snap.agents)[0] = no_warm_agent;

    execute::run_batch_with(
        &store,
        None,
        &batch,
        &config,
        std::time::Duration::from_secs(60),
        |_, _| None,
        || Ok(no_warm_snap.clone()),
        |record| assists.push(record),
    )
    .unwrap();
    assert!(
        crate::store::hibernate::read(&paths).is_empty(),
        "run_batch_with must refuse when no room project root is available"
    );
}

#[cfg(unix)]
#[test]
fn hibernate_resume_preflight_uses_relaunch_login_remediation_text() {
    use std::os::unix::net::UnixDatagram;

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let id = WorkspaceId::from_project_root(&project);
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime.clone()).unwrap();
    let pane: PaneId = "tmux:%10".parse().unwrap();
    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let _sock = UnixDatagram::bind(&sock_path).unwrap();

    let transcript = dir.path().join("session.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();
    let rested = jiff::Timestamp::now() - std::time::Duration::from_secs(600);
    let mut agent = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        "native-login-mismatch".into(),
        crate::agents::AgentStatus::Idle,
        rested,
    );
    agent.name = Some("otter".into());
    agent.turn_ended_at = Some(rested);
    agent.worktree_path = Some(project.display().to_string());
    agent.transcript_path = Some(transcript.display().to_string());
    agent.login = Some("work".parse().unwrap());

    let config = MachineConfig::default();
    let target = HibernateTarget {
        agent: &agent,
        pane_id: &pane,
        root_pid: std::process::id(),
        focused: false,
        project_root: &project,
        label: "@otter",
        replay_refusal: None,
    };
    let outcome = hibernate_agent(&store, &target, &config, false, || {
        Ok(Some((agent.clone(), false)))
    })
    .unwrap();
    match outcome {
        HibernateOutcome::Refused(Hold::ResumePreflight { reason }) => {
            assert!(
                reason.contains("rimz accounts add claude work"),
                "hibernate preflight must carry resume's remediation text, got: {reason}"
            );
        }
        other => panic!("expected ResumePreflight refusal, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn hibernate_resume_preflight_applies_the_restart_posture_refusal() {
    use std::os::unix::net::UnixDatagram;

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let id = WorkspaceId::from_project_root(&project);
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id, &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime.clone()).unwrap();
    let pane: PaneId = "tmux:%11".parse().unwrap();
    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let _sock = UnixDatagram::bind(&sock_path).unwrap();

    let transcript = dir.path().join("session.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();
    let rested = jiff::Timestamp::now() - std::time::Duration::from_secs(600);
    let mut agent = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        "native-kind-changed".into(),
        crate::agents::AgentStatus::Idle,
        rested,
    );
    agent.turn_ended_at = Some(rested);
    agent.worktree_path = Some(project.display().to_string());
    agent.transcript_path = Some(transcript.display().to_string());
    agent.profile = Some("worker".to_owned());

    let config = MachineConfig::default();
    let refusal = "profile worker now names codex; launch it fresh to change providers";
    let target = HibernateTarget {
        agent: &agent,
        pane_id: &pane,
        root_pid: std::process::id(),
        focused: false,
        project_root: &project,
        label: "@worker",
        replay_refusal: Some(refusal),
    };
    let outcome = hibernate_agent(&store, &target, &config, false, || {
        Ok(Some((agent.clone(), false)))
    })
    .unwrap();
    match outcome {
        HibernateOutcome::Refused(Hold::ResumePreflight { reason }) => {
            assert_eq!(
                reason, refusal,
                "hibernate preflight must carry restart's posture refusal"
            );
        }
        other => panic!("expected ResumePreflight refusal, got {other:?}"),
    }
}

#[test]
fn common_holds_honors_active_focus_anchor_and_ignores_other_sessions() {
    let (dir, store, mut agent, policy) = decision_fixture();
    let pane: PaneId = "tmux:%11".parse().unwrap();
    agent.pane = Some(crate::pane::PaneRef::from_id(pane.clone()));
    let anchor = crate::mux::focus_anchor::FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: pane.clone(),
        origin: crate::mux::focus_anchor::FocusOrigin::User,
        repair_generation: None,
        input_at_ms: None,
        issued_at_ms: crate::utils::time::unix_now_ms(),
        applied_at_ms: Some(crate::utils::time::unix_now_ms()),
        state: crate::mux::focus_anchor::FocusIntentState::Applied,
        pre_action: Vec::new(),
        source_pane: None,
        placement: None,
        order: None,
    };
    crate::mux::focus_anchor::store(store.runtime_paths(), &anchor).unwrap();
    assert_eq!(
        check_common_holds(&store, &agent, &policy, false, 2_000),
        Some(Hold::Focused)
    );

    let resolved = crate::workspace::ResolvedWorkspace {
        workspace_id: store.paths().workspace_id.clone(),
        session_name: "rimz-room".into(),
        project_root: dir.path().to_path_buf(),
        cwd_project_root: None,
        worktree_root: dir.path().to_path_buf(),
        worktree_branch: None,
        root_class: crate::workspace::RootClass::Repo,
        mux_hint: None,
    };
    crate::workspace::record::write(
        store.paths(),
        &crate::workspace::record::WorkspaceRecord::from_resolved(&resolved),
    )
    .unwrap();
    assert_eq!(
        check_common_holds(&store, &agent, &policy, false, 2_000),
        None
    );
}

#[test]
fn transient_backoff_doubles_from_initial_and_caps_at_max() {
    let cases = [
        (0, 60),
        (1, 60),
        (2, 120),
        (3, 240),
        (4, 480),
        (5, 900),
        (6, 900),
        (u32::MAX, 900),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|&(attempts, _)| (attempts, transient_backoff(attempts).as_secs()))
        .collect();
    assert_eq!(actual, cases);
}

#[test]
fn refused_wakes_wait_one_two_four_then_eight_minutes() {
    assert_eq!(
        [1, 2, 3, 4, 5, u32::MAX].map(|refusals| wake_retry_gap(refusals).as_secs() / 60),
        [1, 2, 4, 8, 8, 8]
    );
}

#[test]
fn verdict_classes_suppress_and_clear_by_identity_backoff_and_rest() {
    let (_dir, store, mut agent, _policy) = decision_fixture();
    let runtime = store.runtime_paths();
    let pane: PaneId = "tmux:%3".parse().unwrap();
    let mut pane_ref = crate::pane::PaneRef::from_id(pane.clone());
    pane_ref.pane_process_start = Some(jiff::Timestamp::from_second(500).unwrap());
    agent.pane = Some(pane_ref);
    agent.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        "owner-1",
        700,
        Some("ns:1:100".into()),
    ));
    let mut config = MachineConfig::default();
    config.agents.hibernate.after = "30m".into();
    let policy = Policy::lenient(
        &config,
        &SeatPolicy::default(),
        &store.paths().workspace_record,
    );
    let t = |secs: i64| jiff::Timestamp::from_second(1_000 + secs).unwrap();
    let base_id = StructuralIdentity::from_agent(&agent, &pane, 42, Some("build-a"));

    execute::record_verdict(
        runtime,
        &agent.kind,
        &agent.agent_id,
        &Hold::NoWrapper.reason(),
        execute::VerdictInput::Structural(base_id.clone()),
        t(1_800),
    );
    assert!(
        !should_hibernate_agent(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &RuntimeReads::new(runtime),
            &base_id,
            t(1_800),
        ),
        "structural NoWrapper must suppress hibernate"
    );

    let mut new_rest = agent.clone();
    new_rest.last_activity = t(2_000);
    new_rest.turn_ended_at = Some(t(2_000));
    let new_rest_id = StructuralIdentity::from_agent(&new_rest, &pane, 42, Some("build-a"));
    assert!(
        !should_hibernate_agent(
            &new_rest,
            &[],
            None,
            &pane,
            false,
            &policy,
            &RuntimeReads::new(runtime),
            &new_rest_id,
            t(3_800),
        ),
        "a new rest alone must not void a structural verdict"
    );

    let mut daemon_owner_agent = agent.clone();
    daemon_owner_agent.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Daemon,
        "daemon-1",
        999,
        Some("ns:1:999".into()),
    ));
    let daemon_id_1 =
        StructuralIdentity::from_agent(&daemon_owner_agent, &pane, 42, Some("build-a"));
    daemon_owner_agent.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Daemon,
        "daemon-2",
        1000,
        Some("ns:1:1000".into()),
    ));
    let daemon_id_2 =
        StructuralIdentity::from_agent(&daemon_owner_agent, &pane, 42, Some("build-a"));
    assert_eq!(
        daemon_id_1, daemon_id_2,
        "non-Agent runtime owners must not enter structural identity"
    );

    let identity_mutations: [(&str, StructuralIdentity); 7] = [
        ("pane_id", {
            let other_pane: PaneId = "tmux:%99".parse().unwrap();
            StructuralIdentity::from_agent(&agent, &other_pane, 42, Some("build-a"))
        }),
        (
            "pane_pid",
            StructuralIdentity::from_agent(&agent, &pane, 43, Some("build-a")),
        ),
        ("epoch", {
            let mut a = agent.clone();
            a.epoch += 1;
            StructuralIdentity::from_agent(&a, &pane, 42, Some("build-a"))
        }),
        ("owner_pid", {
            let mut a = agent.clone();
            a.runtime_owner.as_mut().unwrap().pid = 701;
            StructuralIdentity::from_agent(&a, &pane, 42, Some("build-a"))
        }),
        ("owner_process_start", {
            let mut a = agent.clone();
            a.runtime_owner.as_mut().unwrap().process_start = Some("ns:1:200".into());
            StructuralIdentity::from_agent(&a, &pane, 42, Some("build-a"))
        }),
        ("pane_process_start", {
            let mut a = agent.clone();
            a.pane.as_mut().unwrap().pane_process_start =
                Some(jiff::Timestamp::from_second(501).unwrap());
            StructuralIdentity::from_agent(&a, &pane, 42, Some("build-a"))
        }),
        (
            "build_id",
            StructuralIdentity::from_agent(&agent, &pane, 42, Some("build-b")),
        ),
    ];
    let mutation_results: Vec<_> = identity_mutations
        .iter()
        .map(|(field, mutated)| {
            (
                *field,
                should_hibernate_agent(
                    &agent,
                    &[],
                    None,
                    &pane,
                    false,
                    &policy,
                    &RuntimeReads::new(runtime),
                    mutated,
                    t(1_800),
                ),
            )
        })
        .collect();
    let expected_mutations: Vec<_> = identity_mutations
        .iter()
        .map(|(field, _)| (*field, true))
        .collect();
    assert_eq!(mutation_results, expected_mutations);

    execute::clear_verdict(runtime, &agent.kind, &agent.agent_id);
    execute::record_verdict(
        runtime,
        &agent.kind,
        &agent.agent_id,
        &Hold::SupervisedRun.reason(),
        execute::VerdictInput::RestScoped,
        t(1_800),
    );
    assert!(
        !should_hibernate_agent(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &RuntimeReads::new(runtime),
            &base_id,
            t(1_800),
        ),
        "rest-scoped verdict suppresses hibernate for this rest"
    );
    let mut rested_later = agent.clone();
    rested_later.last_activity = t(1_801);
    rested_later.turn_ended_at = Some(t(1_801));
    assert!(
        should_hibernate_agent(
            &rested_later,
            &[],
            None,
            &pane,
            false,
            &policy,
            &RuntimeReads::new(runtime),
            &base_id,
            t(3_601),
        ),
        "new rest clears rest-scoped verdict"
    );

    execute::clear_verdict(runtime, &agent.kind, &agent.agent_id);
    let expected_delays = [60_i64, 120, 240, 480, 900, 900];
    let mut now = t(1_800);
    let mut observed = Vec::new();
    for (idx, &delay) in expected_delays.iter().enumerate() {
        execute::record_verdict(
            runtime,
            &agent.kind,
            &agent.agent_id,
            "WrapperNudgeFailed",
            execute::VerdictInput::Transient {
                agent_rested_at: Some(rested_at(&agent)),
            },
            now,
        );
        let before = should_hibernate_agent(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &RuntimeReads::new(runtime),
            &base_id,
            now + std::time::Duration::from_secs((delay - 1) as u64),
        );
        let at_due = should_hibernate_agent(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &RuntimeReads::new(runtime),
            &base_id,
            now + std::time::Duration::from_secs(delay as u64),
        );
        observed.push((idx + 1, !before, at_due));
        now += std::time::Duration::from_secs(delay as u64);
    }
    let expected_backoff: Vec<_> = (1..=expected_delays.len())
        .map(|attempt| (attempt, true, true))
        .collect();
    assert_eq!(observed, expected_backoff);

    let mut reset_agent = agent.clone();
    reset_agent.last_activity = now + std::time::Duration::from_secs(1);
    reset_agent.turn_ended_at = Some(reset_agent.last_activity);
    let after_rest = reset_agent.last_activity + std::time::Duration::from_secs(1_800);
    assert!(
        should_hibernate_agent(
            &reset_agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &RuntimeReads::new(runtime),
            &base_id,
            after_rest,
        ),
        "new rest voids transient verdict"
    );
    execute::record_verdict(
        runtime,
        &reset_agent.kind,
        &reset_agent.agent_id,
        "WrapperNudgeFailed",
        execute::VerdictInput::Transient {
            agent_rested_at: Some(rested_at(&reset_agent)),
        },
        after_rest,
    );
    let record = read_verdicts(runtime)
        .get(&reset_agent.kind, &reset_agent.agent_id)
        .cloned();
    assert!(
        matches!(
            record,
            Some(StageVerdict {
                class: VerdictClass::Transient { attempts: 1, retry_at },
                ..
            }) if retry_at == after_rest + std::time::Duration::from_secs(60)
        ),
        "new rest resets transient backoff attempts to 1 (60s): {record:?}"
    );
}

#[cfg(unix)]
#[test]
fn helper_records_every_outcome_class_and_logs_only_allowed_holds() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let id = WorkspaceId::from_project_root(&project);
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime.clone()).unwrap();
    let pane: PaneId = "tmux:%30".parse().unwrap();
    let transcript = dir.path().join("session.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();
    let now = jiff::Timestamp::now();
    let rested = now - std::time::Duration::from_secs(3_600);
    let mut agent = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        "verdict-outcomes".into(),
        crate::agents::AgentStatus::Idle,
        rested,
    );
    agent.turn_ended_at = Some(rested);
    agent.worktree_path = Some(project.display().to_string());
    agent.transcript_path = Some(transcript.display().to_string());
    let mut config = MachineConfig::default();
    config.agents.hibernate.after = "1m".into();

    let make_snap = |agents: Vec<AgentState>, pid: Option<u32>| {
        let mut snap =
            crate::store::snapshot::SidebarSnapshot::build_with_agents(id.clone(), agents, now);
        snap.project_root = Some(project.clone());
        if let Some(pid) = pid {
            std::sync::Arc::make_mut(&mut snap.agent_panes)
                .push(make_pane_agent(&agent, &pane, pid));
        }
        snap
    };
    let request = HibernateHelperRequest {
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        pane_id: pane.clone(),
        root_pid: 42,
        planned_past: None,
    };
    let batch = single_batch(id.clone(), Some("build-1"), request);
    let clear = || {
        let _ = std::fs::remove_file(verdicts_path(&runtime));
    };
    let read_agent_verdict = || {
        read_verdicts(&runtime)
            .get(&agent.kind, &agent.agent_id)
            .cloned()
    };

    let mut summary = Vec::new();

    clear();
    let missing_snap = make_snap(vec![], None);
    let mut assists = Vec::new();
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(missing_snap.clone()),
        |r| assists.push(r),
    );
    summary.push((
        "agent_missing",
        matches!(
            read_agent_verdict(),
            Some(StageVerdict {
                class: VerdictClass::Transient { .. },
                ..
            })
        ),
        assists.len(),
    ));

    clear();
    let mismatch_snap = make_snap(vec![agent.clone()], Some(99));
    let mut assists = Vec::new();
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(mismatch_snap.clone()),
        |r| assists.push(r),
    );
    summary.push((
        "pane_mismatch",
        matches!(
            read_agent_verdict(),
            Some(StageVerdict {
                class: VerdictClass::Transient { .. },
                ..
            })
        ),
        assists.len(),
    ));

    clear();
    let snap = make_snap(vec![agent.clone()], Some(42));
    let mut assists = Vec::new();
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(snap.clone()),
        |r| assists.push(r),
    );
    summary.push((
        "no_wrapper",
        matches!(
            read_agent_verdict(),
            Some(StageVerdict {
                class: VerdictClass::Structural { .. },
                ..
            })
        ),
        assists.len(),
    ));

    clear();
    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let _sock = std::os::unix::net::UnixDatagram::bind(&sock_path).unwrap();
    let mut focused_snap = snap.clone();
    focused_snap.focused_pane = Some(pane.clone());
    let mut assists = Vec::new();
    let mut refresh_calls = 0usize;
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || {
            refresh_calls += 1;
            if refresh_calls == 1 {
                Ok(snap.clone())
            } else {
                Ok(focused_snap.clone())
            }
        },
        |r| assists.push(r),
    );
    summary.push((
        "recheck_focused",
        matches!(
            read_agent_verdict(),
            Some(StageVerdict {
                class: VerdictClass::Transient { .. },
                ..
            })
        ),
        assists.len(),
    ));

    clear();
    let mut assists = Vec::new();
    execute::run_batch_with(
        &store,
        Some(&project),
        &batch,
        &config,
        std::time::Duration::from_secs(60),
        |_, _| Some("profile changed".into()),
        || Ok(snap.clone()),
        |r| assists.push(r),
    )
    .unwrap();
    summary.push((
        "resume_preflight",
        matches!(
            read_agent_verdict(),
            Some(StageVerdict {
                class: VerdictClass::RestScoped,
                ..
            })
        ),
        assists.len(),
    ));

    clear();
    let mut child = {
        use std::io::BufRead as _;
        use std::os::unix::process::CommandExt as _;
        use std::process::{Command, Stdio};

        let mut proc_child = Command::new("/bin/sh")
            .arg0("rimz")
            .args([
                "-c",
                "/bin/sh -c 'printf ready\\\\n; read x' pi --no-session; true",
                "agents",
                "exec",
                "--",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn fake exec wrapper with pi --no-session child");
        let mut ready = String::new();
        std::io::BufReader::new(proc_child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready.trim(), "ready");
        proc_child
    };
    let wrapper_pid = child.id();
    let mut pi_agent = agent;
    pi_agent.kind = AgentKind::new_unchecked("pi");
    pi_agent.agent_id = "pi-no-session".into();
    let mut pi_snap = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        id.clone(),
        vec![pi_agent.clone()],
        now,
    );
    pi_snap.project_root = Some(project.clone());
    std::sync::Arc::make_mut(&mut pi_snap.agent_panes).push(make_pane_agent(
        &pi_agent,
        &pane,
        wrapper_pid,
    ));
    let pi_batch = single_batch(
        id,
        Some("build-1"),
        HibernateHelperRequest {
            kind: pi_agent.kind.clone(),
            agent_id: pi_agent.agent_id.clone(),
            pane_id: pane,
            root_pid: wrapper_pid,
            planned_past: None,
        },
    );
    let mut assists = Vec::new();
    run_batch(
        &store,
        &project,
        &pi_batch,
        &config,
        || Ok(pi_snap.clone()),
        |r| assists.push(r),
    );
    drop(child.stdin.take());
    let _ = child.wait();
    let pi_verdict = read_verdicts(&runtime)
        .get(&pi_agent.kind, &pi_agent.agent_id)
        .cloned();
    summary.push((
        "session_persistence_disabled",
        matches!(
            pi_verdict,
            Some(StageVerdict {
                ref reason,
                class: VerdictClass::Structural { .. },
                ..
            }) if reason == &Hold::SessionPersistenceDisabled { flag: "--no-session".into() }.reason()
        ),
        assists.len(),
    ));

    assert_eq!(
        summary,
        vec![
            ("agent_missing", true, 0),
            ("pane_mismatch", true, 0),
            ("no_wrapper", true, 1),
            ("recheck_focused", true, 0),
            ("resume_preflight", true, 1),
            ("session_persistence_disabled", true, 1),
        ]
    );
}

#[test]
fn producer_batches_due_agents_under_single_flight_lock_and_verdict_suppression() {
    for count in [10usize, 200usize] {
        let (_dir, project, store, config, mut snapshot) = batch_fixture(count);
        let paths = store.paths();
        let runtime = store.runtime_paths();
        let focused_pane: PaneId = "tmux:%999".parse().unwrap();
        crate::store::hibernate::record(
            paths,
            hibernating_entry(
                AgentKind::new_unchecked("claude"),
                "waking-pane".into(),
                focused_pane.clone(),
                snapshot.now - std::time::Duration::from_secs(600),
                50,
            ),
        )
        .unwrap();
        snapshot.focused_pane = Some(focused_pane.clone());

        let mut helper_spawns = Vec::new();
        let mut wake_spawns = Vec::new();
        hibernate_idle_agents_with(
            &snapshot,
            paths,
            runtime,
            &config,
            &SeatPolicy::default(),
            Some("build-1"),
            |path| {
                helper_spawns.push(path.to_path_buf());
                true
            },
            |pane| wake_spawns.push(pane.clone()),
        );
        assert_eq!(wake_spawns, vec![focused_pane]);
        assert_eq!(
            helper_spawns.len(),
            1,
            "N={count}: pass 1 must spawn exactly one batch helper"
        );
        assert_eq!(
            live_batch_files(runtime),
            helper_spawns,
            "N={count}: pass 1 must publish exactly one request file"
        );
        assert!(
            !verdicts_path(runtime).exists(),
            "N={count}: producer must write no verdict file"
        );
        assert_eq!(
            crate::store::hibernate::read(paths).len(),
            1,
            "N={count}: producer must not write store entries"
        );

        let batch_lock =
            crate::disk::lock::WorkspaceLock::try_acquire(&paths.lock_path(BATCH_LOCK_NAME))
                .unwrap()
                .expect("batch lock free after producer probe dropped");
        let mut held_spawns = Vec::new();
        hibernate_idle_agents_with(
            &snapshot,
            paths,
            runtime,
            &config,
            &SeatPolicy::default(),
            Some("build-1"),
            |path| {
                held_spawns.push(path.to_path_buf());
                true
            },
            |_| {},
        );
        assert!(
            held_spawns.is_empty(),
            "N={count}: held batch lock must suppress spawning"
        );
        assert_eq!(
            live_batch_files(runtime).len(),
            1,
            "N={count}: held batch lock must not write another request file"
        );

        drop(batch_lock);
        let mut recovered_spawns = Vec::new();
        hibernate_idle_agents_with(
            &snapshot,
            paths,
            runtime,
            &config,
            &SeatPolicy::default(),
            Some("build-1"),
            |path| {
                recovered_spawns.push(path.to_path_buf());
                true
            },
            |_| {},
        );
        assert_eq!(
            recovered_spawns.len(),
            1,
            "N={count}: lease drop with orphaned request file must allow the next pass to spawn"
        );
        assert_ne!(
            recovered_spawns[0], helper_spawns[0],
            "N={count}: each spawn must write a unique request file"
        );
        let _ = std::fs::remove_file(&helper_spawns[0]);

        let batch = HibernateBatchRequest::take_file(&recovered_spawns[0]).unwrap();
        assert!(!recovered_spawns[0].exists());
        assert_eq!(batch.requests.len(), count);
        run_batch(
            &store,
            &project,
            &batch,
            &config,
            || Ok(snapshot.clone()),
            |_| {},
        );

        let mut pass2_spawns = Vec::new();
        hibernate_idle_agents_with(
            &snapshot,
            paths,
            runtime,
            &config,
            &SeatPolicy::default(),
            Some("build-1"),
            |path| {
                pass2_spawns.push(path.to_path_buf());
                true
            },
            |_| {},
        );
        assert!(
            pass2_spawns.is_empty(),
            "N={count}: pass 2 after structural NoWrapper on every agent must spawn zero helpers"
        );
        assert!(
            live_batch_files(runtime).is_empty(),
            "N={count}: pass 2 must write zero request files"
        );
    }
}

#[test]
fn producer_refires_structural_verdict_only_when_identity_changes() {
    let (_dir, project, store, config, snapshot) = batch_fixture(1);
    let paths = store.paths();
    let runtime = store.runtime_paths();
    let spawn_once =
        |snap: &crate::store::snapshot::SidebarSnapshot, build_id: Option<&str>| -> Vec<PathBuf> {
            let mut spawned = Vec::new();
            hibernate_idle_agents_with(
                snap,
                paths,
                runtime,
                &config,
                &SeatPolicy::default(),
                build_id,
                |path| {
                    spawned.push(path.to_path_buf());
                    true
                },
                |_| {},
            );
            spawned
        };

    let first = spawn_once(&snapshot, Some("build-1"));
    assert_eq!(first.len(), 1);
    let batch = HibernateBatchRequest::take_file(&first[0]).unwrap();
    assert_eq!(
        batch.build_id.as_deref(),
        Some("build-1"),
        "batch request must carry the producer's build id"
    );
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(snapshot.clone()),
        |_| {},
    );
    let recorded_build_id = read_verdicts(runtime)
        .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
        .and_then(|verdict| match &verdict.class {
            VerdictClass::Structural { identity } => identity.build_id.clone(),
            _ => None,
        });
    assert_eq!(
        recorded_build_id.as_deref(),
        Some("build-1"),
        "helper must key structural verdicts with the producer's build id from the batch request"
    );

    assert!(spawn_once(&snapshot, Some("build-1")).is_empty());

    let mut new_rest = snapshot.clone();
    let later_rest = snapshot.now + std::time::Duration::from_secs(10);
    std::sync::Arc::make_mut(&mut new_rest.agents)[0].last_activity = later_rest;
    std::sync::Arc::make_mut(&mut new_rest.agents)[0].turn_ended_at = Some(later_rest);
    new_rest.now = later_rest + std::time::Duration::from_secs(600);
    assert!(
        spawn_once(&new_rest, Some("build-1")).is_empty(),
        "new rest alone must not void a structural verdict"
    );

    type IdentityCase = (
        &'static str,
        fn(&mut crate::store::snapshot::SidebarSnapshot),
        Option<&'static str>,
    );
    let cases: [IdentityCase; 6] = [
        (
            "pane_pid",
            |snap| {
                std::sync::Arc::make_mut(&mut snap.agent_panes)[0].pane_pid = Some(9_001);
            },
            Some("build-1"),
        ),
        (
            "epoch",
            |snap| {
                std::sync::Arc::make_mut(&mut snap.agents)[0].epoch = 2;
            },
            Some("build-1"),
        ),
        (
            "owner_pid",
            |snap| {
                std::sync::Arc::make_mut(&mut snap.agents)[0]
                    .runtime_owner
                    .as_mut()
                    .unwrap()
                    .pid = 9_002;
            },
            Some("build-1"),
        ),
        (
            "owner_process_start",
            |snap| {
                std::sync::Arc::make_mut(&mut snap.agents)[0]
                    .runtime_owner
                    .as_mut()
                    .unwrap()
                    .process_start = Some("owner-new".into());
            },
            Some("build-1"),
        ),
        (
            "pane_process_start",
            |snap| {
                std::sync::Arc::make_mut(&mut snap.agents)[0]
                    .pane
                    .as_mut()
                    .unwrap()
                    .pane_process_start = Some(jiff::Timestamp::from_second(99_999).unwrap());
            },
            Some("build-1"),
        ),
        ("build_id", |_| {}, Some("build-2")),
    ];

    for (label, mutate, build_id) in cases {
        let mut mutated = snapshot.clone();
        mutate(&mut mutated);
        let spawned = spawn_once(&mutated, build_id);
        assert_eq!(
            spawned.len(),
            1,
            "{label} change must void structural verdict and trigger a batch spawn"
        );
        let _ = std::fs::remove_file(&spawned[0]);
    }
}

#[test]
fn batch_helper_bounds_wall_time_and_leaves_remaining_agents_for_next_pass() {
    let (_dir, project, store, config, snapshot) = batch_fixture(3);
    let wall_batch = HibernateBatchRequest {
        workspace_id: store.paths().workspace_id.clone(),
        build_id: Some("build-1".into()),
        requests: (0..3)
            .map(|idx| HibernateHelperRequest {
                kind: snapshot.agents[idx].kind.clone(),
                agent_id: snapshot.agents[idx].agent_id.clone(),
                pane_id: snapshot.agent_panes[idx].pane_id.clone(),
                root_pid: snapshot.agent_panes[idx].pane_pid.unwrap(),
                planned_past: None,
            })
            .collect(),
    };
    let mut refreshed = 0usize;
    execute::run_batch_with(
        &store,
        Some(&project),
        &wall_batch,
        &config,
        std::time::Duration::ZERO,
        |_, _| None,
        || {
            refreshed += 1;
            Ok(snapshot.clone())
        },
        |_| {},
    )
    .unwrap();
    assert_eq!(
        refreshed, 1,
        "wall-time bound must stop between agents, leaving remaining agents for the next pass"
    );
    let wall_verdicts = read_verdicts(store.runtime_paths());
    assert!(
        matches!(
            wall_verdicts.get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id),
            Some(StageVerdict {
                class: VerdictClass::Structural { .. },
                ..
            })
        ),
        "a wall-bounded helper must persist settled verdicts before stopping"
    );
    assert!(
        wall_verdicts
            .get(&snapshot.agents[1].kind, &snapshot.agents[1].agent_id)
            .is_none()
            && wall_verdicts
                .get(&snapshot.agents[2].kind, &snapshot.agents[2].agent_id)
                .is_none()
    );
    let mut remaining_batch = Vec::new();
    hibernate_idle_agents_with(
        &snapshot,
        store.paths(),
        store.runtime_paths(),
        &config,
        &SeatPolicy::default(),
        Some("build-1"),
        |path| {
            remaining_batch.push(HibernateBatchRequest::take_file(path).unwrap());
            true
        },
        |_| {},
    );
    assert_eq!(remaining_batch.len(), 1);
    assert_eq!(remaining_batch[0].requests.len(), 2);
}

#[test]
fn batch_helper_exits_cleanly_when_lock_held_and_always_unlinks_request_file() {
    let (_dir, project, store, config, snapshot) = batch_fixture(2);
    let paths = store.paths();
    let runtime = store.runtime_paths();
    let batch = HibernateBatchRequest {
        workspace_id: paths.workspace_id.clone(),
        build_id: Some("build-1".into()),
        requests: (0..2)
            .map(|idx| HibernateHelperRequest {
                kind: snapshot.agents[idx].kind.clone(),
                agent_id: snapshot.agents[idx].agent_id.clone(),
                pane_id: snapshot.agent_panes[idx].pane_id.clone(),
                root_pid: snapshot.agent_panes[idx].pane_pid.unwrap(),
                planned_past: None,
            })
            .collect(),
    };
    let req_path = batch_request_path(runtime);
    crate::disk::atomic::write_temp_then_rename_cache(&req_path, &batch).unwrap();
    assert!(req_path.exists());

    let _held = crate::disk::lock::WorkspaceLock::try_acquire(&paths.lock_path(BATCH_LOCK_NAME))
        .unwrap()
        .expect("lock free");
    let decoded = HibernateBatchRequest::take_file(&req_path).unwrap();
    assert!(
        !req_path.exists(),
        "request file must be unlinked even when the helper will exit on a held lock"
    );
    let mut assists = Vec::new();
    execute::run_batch_with(
        &store,
        Some(&project),
        &decoded,
        &config,
        std::time::Duration::from_secs(60),
        |_, _| panic!("held lock must not evaluate replay_refusal"),
        || panic!("held lock must not refresh snapshot or touch agents"),
        |record| assists.push(record),
    )
    .unwrap();
    assert!(assists.is_empty());
    assert!(crate::store::hibernate::read(paths).is_empty());
    assert!(!verdicts_path(runtime).exists());

    let bad_path = batch_request_path(runtime);
    std::fs::create_dir_all(bad_path.parent().unwrap()).unwrap();
    std::fs::write(&bad_path, "{not json").unwrap();
    let err = HibernateBatchRequest::take_file(&bad_path).unwrap_err();
    assert!(matches!(err, HibernateErr::RequestParse { .. }));
    assert!(
        !bad_path.exists(),
        "malformed request file must still be unlinked on parse error"
    );
}

#[cfg(unix)]
#[test]
fn verdicts_live_in_one_workspace_file_cached_once_per_pass_and_pruned_on_write() {
    use crate::store::hibernate::Stage;
    use std::os::unix::net::UnixDatagram;

    let (dir, project, store, config, mut snapshot) = batch_fixture(4);
    let paths = store.paths();
    let runtime = store.runtime_paths();
    let transcript = dir.path().join("prune.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();
    for agent in std::sync::Arc::make_mut(&mut snapshot.agents).iter_mut() {
        agent.worktree_path = Some(project.display().to_string());
        agent.transcript_path = Some(transcript.display().to_string());
    }
    let batch = HibernateBatchRequest {
        workspace_id: paths.workspace_id.clone(),
        build_id: Some("build-1".into()),
        requests: (0..2)
            .map(|idx| HibernateHelperRequest {
                kind: snapshot.agents[idx].kind.clone(),
                agent_id: snapshot.agents[idx].agent_id.clone(),
                pane_id: snapshot.agent_panes[idx].pane_id.clone(),
                root_pid: snapshot.agent_panes[idx].pane_pid.unwrap(),
                planned_past: None,
            })
            .collect(),
    };
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(snapshot.clone()),
        |_| {},
    );

    let single_path = verdicts_path(runtime);
    assert!(
        single_path.is_file(),
        "helper must write the single workspace verdict file at {}",
        single_path.display()
    );
    for idx in 0..2 {
        let legacy = runtime.live_path("hibernate").join(format!(
            "{}.json",
            verdict_key(&snapshot.agents[idx].kind, &snapshot.agents[idx].agent_id)
        ));
        assert!(
            !legacy.exists(),
            "per-agent verdict file must not be written: {}",
            legacy.display()
        );
    }
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&single_path).unwrap()).unwrap();
    let key0 = verdict_key(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id);
    let key1 = verdict_key(&snapshot.agents[1].kind, &snapshot.agents[1].agent_id);
    assert!(raw.get(&key0).is_some());
    assert!(raw.get(&key1).is_some());

    let policy = Policy::lenient(
        &config,
        &SeatPolicy::default(),
        &store.paths().workspace_record,
    );
    let reads = RuntimeReads::new(runtime);
    let id0 = StructuralIdentity::from_agent(
        &snapshot.agents[0],
        &snapshot.agent_panes[0].pane_id,
        snapshot.agent_panes[0].pane_pid.unwrap(),
        Some("build-1"),
    );
    let id1 = StructuralIdentity::from_agent(
        &snapshot.agents[1],
        &snapshot.agent_panes[1].pane_id,
        snapshot.agent_panes[1].pane_pid.unwrap(),
        Some("build-1"),
    );
    assert!(!should_hibernate_agent(
        &snapshot.agents[0],
        &snapshot.agents,
        None,
        &snapshot.agent_panes[0].pane_id,
        false,
        &policy,
        &reads,
        &id0,
        snapshot.now,
    ));
    assert!(
        reads.focus_anchor.get().is_none() && reads.workspace_wake_stamp.get().is_none(),
        "verdict lookup must run before common_holds so suppressed agents skip per-pane and hold reads"
    );

    std::fs::remove_file(&single_path).unwrap();
    assert!(
        !should_hibernate_agent(
            &snapshot.agents[1],
            &snapshot.agents,
            None,
            &snapshot.agent_panes[1].pane_id,
            false,
            &policy,
            &reads,
            &id1,
            snapshot.now,
        ),
        "RuntimeReads must reuse the verdict file read once per pass without re-reading disk"
    );
    assert!(
        should_hibernate_agent(
            &snapshot.agents[1],
            &snapshot.agents,
            None,
            &snapshot.agent_panes[1].pane_id,
            false,
            &policy,
            &RuntimeReads::new(runtime),
            &id1,
            snapshot.now,
        ),
        "a fresh pass sees the deleted verdict file"
    );

    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(snapshot.clone()),
        |_| {},
    );
    let req2 = HibernateHelperRequest {
        kind: snapshot.agents[2].kind.clone(),
        agent_id: snapshot.agents[2].agent_id.clone(),
        pane_id: snapshot.agent_panes[2].pane_id.clone(),
        root_pid: snapshot.agent_panes[2].pane_pid.unwrap(),
        planned_past: None,
    };
    let batch2 = single_batch(paths.workspace_id.clone(), Some("build-1"), req2);
    run_batch(&store, &project, &batch2, &config, refresh_err, |_| {});
    let after_err = read_verdicts(runtime);
    assert!(
        after_err
            .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
            .is_some()
            && after_err
                .get(&snapshot.agents[1].kind, &snapshot.agents[1].agent_id)
                .is_some()
            && after_err
                .get(&snapshot.agents[2].kind, &snapshot.agents[2].agent_id)
                .is_some(),
        "a refresh failure with no snapshot must record the transient verdict without pruning existing entries"
    );

    let mut shrunk = snapshot.clone();
    std::sync::Arc::make_mut(&mut shrunk.agents).remove(0);
    std::sync::Arc::make_mut(&mut shrunk.agent_panes).remove(0);
    let req3 = HibernateHelperRequest {
        kind: snapshot.agents[3].kind.clone(),
        agent_id: snapshot.agents[3].agent_id.clone(),
        pane_id: snapshot.agent_panes[3].pane_id.clone(),
        root_pid: snapshot.agent_panes[3].pane_pid.unwrap(),
        planned_past: None,
    };
    let batch3 = single_batch(paths.workspace_id.clone(), Some("build-1"), req3);
    run_batch(
        &store,
        &project,
        &batch3,
        &config,
        || Ok(shrunk.clone()),
        |_| {},
    );
    let after_prune = read_verdicts(runtime);
    assert!(
        after_prune
            .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
            .is_none(),
        "entries for agents gone from the snapshot must be pruned on the next helper write"
    );
    assert!(
        after_prune
            .get(&snapshot.agents[1].kind, &snapshot.agents[1].agent_id)
            .is_some(),
        "live agents in the snapshot must keep their verdicts"
    );
    assert!(
        after_prune
            .get(&snapshot.agents[2].kind, &snapshot.agents[2].agent_id)
            .is_some(),
        "live agents with transient verdicts must stay in the snapshot"
    );
    assert!(
        matches!(
            after_prune.get(&snapshot.agents[3].kind, &snapshot.agents[3].agent_id),
            Some(StageVerdict {
                class: VerdictClass::Structural { .. },
                ..
            })
        ),
        "newly settled live agent must have its verdict recorded"
    );

    let mut only_one = snapshot.clone();
    only_one.agents = std::sync::Arc::new(vec![snapshot.agents[1].clone()]);
    only_one.agent_panes = std::sync::Arc::new(vec![snapshot.agent_panes[1].clone()]);
    let pane1 = snapshot.agent_panes[1].pane_id.clone();
    let sock_path = runtime.wrapper_control_socket_path(&pane1);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let sock = UnixDatagram::bind(&sock_path).unwrap();
    sock.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let responder_paths = paths.clone();
    let responder = std::thread::spawn(move || {
        let mut buf = [0u8; 4];
        let (len, _) = sock.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..len], b"u");
        let mut entry = crate::store::hibernate::read(&responder_paths)
            .into_iter()
            .next()
            .expect("stopping entry present");
        entry.stage = Stage::Hibernating;
        entry.since = jiff::Timestamp::now();
        entry.reclaimed_bytes = 1024;
        entry.wrapper_pid = Some(std::process::id());
        crate::store::hibernate::record(&responder_paths, entry).unwrap();
    });
    let req1 = HibernateHelperRequest {
        kind: snapshot.agents[1].kind.clone(),
        agent_id: snapshot.agents[1].agent_id.clone(),
        pane_id: pane1,
        root_pid: snapshot.agent_panes[1].pane_pid.unwrap(),
        planned_past: None,
    };
    run_batch(
        &store,
        &project,
        &single_batch(paths.workspace_id.clone(), Some("build-2"), req1),
        &config,
        || Ok(only_one.clone()),
        |_| {},
    );
    responder.join().unwrap();
    assert!(
        !single_path.exists(),
        "clearing the last remaining verdict after pruning gone agents must unlink verdicts.json"
    );
}

#[cfg(unix)]
#[test]
fn assist_dedupe_survives_routine_refusals() {
    use crate::store::run::RunStatus;
    use std::os::unix::net::UnixDatagram;

    let (dir_h, project_h, store_h, config_h, mut snap_h) = batch_fixture(1);
    let paths_h = store_h.paths();
    let runtime_h = store_h.runtime_paths();
    let transcript = dir_h.path().join("dedupe-hibernate.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();
    let now_h = jiff::Timestamp::now();
    let rested_1 = now_h - std::time::Duration::from_secs(600);
    let agent_h = &mut std::sync::Arc::make_mut(&mut snap_h.agents)[0];
    agent_h.name = Some("step".into());
    agent_h.launch_id = Some("launch_dedupe".into());
    agent_h.last_activity = rested_1;
    agent_h.turn_ended_at = Some(rested_1);
    agent_h.worktree_path = Some(project_h.display().to_string());
    agent_h.transcript_path = Some(transcript.display().to_string());
    let pane_h = snap_h.agent_panes[0].pane_id.clone();
    let sock_path = runtime_h.wrapper_control_socket_path(&pane_h);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let _sock = UnixDatagram::bind(&sock_path).unwrap();
    let run = TestRun::new(
        &paths_h.workspace_id,
        &snap_h.agents[0].kind,
        &project_h,
        RunStatus::Running,
    )
    .session()
    .workflow_step("step", "launch_dedupe")
    .build();
    crate::harness::run::create(paths_h, &run).unwrap();
    let batch_h = single_batch(
        paths_h.workspace_id.clone(),
        Some("build-1"),
        HibernateHelperRequest {
            kind: snap_h.agents[0].kind.clone(),
            agent_id: snap_h.agents[0].agent_id.clone(),
            pane_id: pane_h.clone(),
            root_pid: snap_h.agent_panes[0].pane_pid.unwrap(),
            planned_past: None,
        },
    );

    let mut hibernate_assists = Vec::new();
    run_batch(
        &store_h,
        &project_h,
        &batch_h,
        &config_h,
        || Ok(snap_h.clone()),
        |record| hibernate_assists.push(record),
    );
    assert_eq!(hibernate_assists.len(), 1, "{hibernate_assists:?}");

    let mut verdicts_h = read_verdicts(runtime_h);
    let key_h = verdict_key(&snap_h.agents[0].kind, &snap_h.agents[0].agent_id);
    verdicts_h.0.get_mut(&key_h).unwrap().recorded_at = now_h - std::time::Duration::from_secs(300);
    crate::disk::atomic::write_temp_then_rename_cache(&verdicts_path(runtime_h), &verdicts_h)
        .unwrap();

    let rested_2 = now_h - std::time::Duration::from_secs(120);
    let agent_h = &mut std::sync::Arc::make_mut(&mut snap_h.agents)[0];
    agent_h.last_activity = rested_2;
    agent_h.turn_ended_at = Some(rested_2);
    let mut focused_snap_h = snap_h.clone();
    focused_snap_h.focused_pane = Some(pane_h);
    let mut refresh_calls = 0usize;
    run_batch(
        &store_h,
        &project_h,
        &batch_h,
        &config_h,
        || {
            refresh_calls += 1;
            if refresh_calls == 1 {
                Ok(snap_h.clone())
            } else {
                Ok(focused_snap_h.clone())
            }
        },
        |record| hibernate_assists.push(record),
    );
    assert_eq!(hibernate_assists.len(), 1, "{hibernate_assists:?}");

    let mut verdicts_h = read_verdicts(runtime_h);
    if let VerdictClass::Transient { retry_at, .. } =
        &mut verdicts_h.0.get_mut(&key_h).unwrap().class
    {
        *retry_at = jiff::Timestamp::now() - std::time::Duration::from_secs(1);
    }
    crate::disk::atomic::write_temp_then_rename_cache(&verdicts_path(runtime_h), &verdicts_h)
        .unwrap();

    run_batch(
        &store_h,
        &project_h,
        &batch_h,
        &config_h,
        || Ok(snap_h.clone()),
        |record| hibernate_assists.push(record),
    );
    assert_eq!(
        hibernate_assists.len(),
        1,
        "SupervisedRun across a new rest and intervening routine refusal must not repeat its assist: {hibernate_assists:?}"
    );
    let final_verdict = read_verdicts(runtime_h)
        .get(&snap_h.agents[0].kind, &snap_h.agents[0].agent_id)
        .cloned();
    assert!(
        matches!(
            final_verdict,
            Some(StageVerdict {
                class: VerdictClass::RestScoped,
                ..
            })
        ),
        "final verdict must be RestScoped: {final_verdict:?}"
    );
}

#[cfg(unix)]
#[test]
fn pre_plan_early_returns_leave_standing_latches_unchanged() {
    let (dir, project, store, config, snapshot) = batch_fixture(1);
    let paths = store.paths();
    let runtime = store.runtime_paths();
    let pane = snapshot.agent_panes[0].pane_id.clone();
    let live_pid = snapshot.agent_panes[0].pane_pid.unwrap();
    let live_batch = single_batch(
        paths.workspace_id.clone(),
        Some("build-1"),
        HibernateHelperRequest {
            kind: snapshot.agents[0].kind.clone(),
            agent_id: snapshot.agents[0].agent_id.clone(),
            pane_id: pane.clone(),
            root_pid: live_pid,
            planned_past: None,
        },
    );
    run_batch(
        &store,
        &project,
        &live_batch,
        &config,
        || Ok(snapshot.clone()),
        |_| {},
    );
    let before_bytes = std::fs::read(verdicts_path(runtime)).unwrap();

    execute::run_batch_with(
        &store,
        None,
        &live_batch,
        &config,
        std::time::Duration::from_secs(60),
        |_, _| None,
        || unreachable!(),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        std::fs::read(verdicts_path(runtime)).unwrap(),
        before_bytes,
        "missing project root early return must leave structural verdicts.json byte-identical"
    );

    let stale_batch = single_batch(
        paths.workspace_id.clone(),
        Some("build-1"),
        HibernateHelperRequest {
            root_pid: live_pid + 99,
            ..live_batch.requests[0].clone()
        },
    );
    run_batch(
        &store,
        &project,
        &stale_batch,
        &config,
        || Ok(snapshot.clone()),
        |_| {},
    );
    assert_eq!(
        std::fs::read(verdicts_path(runtime)).unwrap(),
        before_bytes,
        "stale pane pid early return must leave structural verdicts.json byte-identical"
    );

    let mut empty_snap = snapshot.clone();
    empty_snap.agents = std::sync::Arc::new(vec![]);
    empty_snap.agent_panes = std::sync::Arc::new(vec![]);
    run_batch(
        &store,
        &project,
        &live_batch,
        &config,
        || Ok(empty_snap.clone()),
        |_| {},
    );
    assert_eq!(
        std::fs::read(verdicts_path(runtime)).unwrap(),
        before_bytes,
        "missing agent early return must leave structural verdicts.json byte-identical"
    );

    run_batch(&store, &project, &live_batch, &config, refresh_err, |_| {});
    assert_eq!(
        std::fs::read(verdicts_path(runtime)).unwrap(),
        before_bytes,
        "refresh error early return must leave structural verdicts.json byte-identical"
    );

    let mut later_snap = snapshot.clone();
    later_snap.now = snapshot.now + std::time::Duration::from_secs(3_600);
    let mut spawned = Vec::new();
    hibernate_idle_agents_with(
        &later_snap,
        paths,
        runtime,
        &config,
        &SeatPolicy::default(),
        Some("build-1"),
        |path| {
            spawned.push(path.to_path_buf());
            true
        },
        |_| {},
    );
    assert!(
        spawned.is_empty(),
        "producer must keep suppressing structural verdict after stale early returns: {spawned:?}"
    );

    let _ = std::fs::remove_file(verdicts_path(runtime));
    let transcript = dir.path().join("early-rest-scoped.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();
    let mut hibernate_snap = snapshot;
    let now_h = jiff::Timestamp::now();
    let rested_1 = now_h - std::time::Duration::from_secs(600);
    let agent_h = &mut std::sync::Arc::make_mut(&mut hibernate_snap.agents)[0];
    agent_h.last_activity = rested_1;
    agent_h.turn_ended_at = Some(rested_1);
    agent_h.worktree_path = Some(project.display().to_string());
    agent_h.transcript_path = Some(transcript.display().to_string());
    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let _sock = std::os::unix::net::UnixDatagram::bind(&sock_path).unwrap();
    execute::run_batch_with(
        &store,
        Some(&project),
        &live_batch,
        &config,
        std::time::Duration::from_secs(60),
        |agent, peers| {
            assert_eq!(peers.len(), hibernate_snap.agents.len());
            assert!(peers.iter().any(|peer| {
                peer.agent_id == agent.agent_id && peer.turn_ended_at == Some(rested_1)
            }));
            Some("profile changed".into())
        },
        || Ok(hibernate_snap.clone()),
        |_| {},
    )
    .unwrap();
    let before_rest_bytes = std::fs::read(verdicts_path(runtime)).unwrap();
    execute::run_batch_with(
        &store,
        Some(&project),
        &stale_batch,
        &config,
        std::time::Duration::from_secs(60),
        |_, _| unreachable!(),
        || Ok(hibernate_snap.clone()),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        std::fs::read(verdicts_path(runtime)).unwrap(),
        before_rest_bytes,
        "stale early return must leave RestScoped verdicts.json byte-identical"
    );

    let mut verdicts_h = read_verdicts(runtime);
    let key_h = verdict_key(
        &hibernate_snap.agents[0].kind,
        &hibernate_snap.agents[0].agent_id,
    );
    verdicts_h.0.get_mut(&key_h).unwrap().recorded_at = now_h - std::time::Duration::from_secs(300);
    crate::disk::atomic::write_temp_then_rename_cache(&verdicts_path(runtime), &verdicts_h)
        .unwrap();
    let mut focused_hibernate_snap = hibernate_snap.clone();
    let rested_2 = now_h - std::time::Duration::from_secs(120);
    let focused_agent = &mut std::sync::Arc::make_mut(&mut focused_hibernate_snap.agents)[0];
    focused_agent.last_activity = rested_2;
    focused_agent.turn_ended_at = Some(rested_2);
    focused_hibernate_snap.focused_pane = Some(pane);
    execute::run_batch_with(
        &store,
        Some(&project),
        &live_batch,
        &config,
        std::time::Duration::from_secs(60),
        |_, _| unreachable!(),
        || Ok(focused_hibernate_snap.clone()),
        |_| {},
    )
    .unwrap();
    let replanned = read_verdicts(runtime)
        .get(
            &hibernate_snap.agents[0].kind,
            &hibernate_snap.agents[0].agent_id,
        )
        .cloned();
    assert!(
        matches!(
            replanned,
            Some(StageVerdict {
                ref reason,
                assisted_reason: Some(ref assisted),
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if reason == "no longer due on re-plan"
                && assisted == &Hold::ResumePreflight { reason: "profile changed".into() }.reason()
        ),
        "no longer due on re-plan must replace an expired RestScoped slot while preserving assisted_reason: {replanned:?}"
    );
}

#[test]
fn stale_latch_pre_plan_early_return_backs_off_instead_of_requeueing() {
    let mut results = Vec::new();

    {
        let (_dir, project, store, config, snapshot) = batch_fixture(1);
        let runtime = store.runtime_paths();

        let pass1 = queue_idle_batches(&snapshot, &store, &config, "build-1");
        assert_eq!(pass1.len(), 1);
        run_batch(
            &store,
            &project,
            &pass1[0].1,
            &config,
            || Ok(snapshot.clone()),
            |_| {},
        );

        let pass2 = queue_idle_batches(&snapshot, &store, &config, "build-2");
        assert_eq!(pass2.len(), 1);
        run_batch(&store, &project, &pass2[0].1, &config, refresh_err, |_| {});

        let verdict = read_verdicts(runtime)
            .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
            .cloned();
        let is_transient = matches!(
            verdict,
            Some(StageVerdict {
                assisted_reason: Some(ref assisted),
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if assisted == &Hold::NoWrapper.reason()
        );
        let pass3 = queue_idle_batches(&snapshot, &store, &config, "build-2");
        results.push(("structural", is_transient, pass3.is_empty()));
    }

    {
        let (_dir, project, store, config, snapshot) = batch_fixture(1);
        let runtime = store.runtime_paths();

        let prior_recorded = rested_at(&snapshot.agents[0]) - std::time::Duration::from_secs(60);
        let preflight_reason = Hold::ResumePreflight {
            reason: "profile changed".into(),
        }
        .reason();
        execute::record_verdict(
            runtime,
            &snapshot.agents[0].kind,
            &snapshot.agents[0].agent_id,
            &preflight_reason,
            execute::VerdictInput::RestScoped,
            prior_recorded,
        );

        let pass1 = queue_idle_batches(&snapshot, &store, &config, "build-1");
        assert_eq!(pass1.len(), 1);
        run_batch(&store, &project, &pass1[0].1, &config, refresh_err, |_| {});

        let verdict = read_verdicts(runtime)
            .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
            .cloned();
        let is_transient = matches!(
            verdict,
            Some(StageVerdict {
                assisted_reason: Some(ref assisted),
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if assisted == &preflight_reason
        );
        let pass2 = queue_idle_batches(&snapshot, &store, &config, "build-1");
        results.push(("rest_scoped", is_transient, pass2.is_empty()));
    }

    assert_eq!(
        results,
        vec![("structural", true, true), ("rest_scoped", true, true)]
    );
}

#[test]
fn matching_or_fresher_latch_landing_before_pre_plan_early_return_stays_unchanged() {
    let (_dir, project, store, config, snapshot) = batch_fixture(1);
    let runtime = store.runtime_paths();

    let raced = queue_idle_batches(&snapshot, &store, &config, "build-1");
    assert_eq!(raced.len(), 1);
    let (raw_without_latch, raced_batch) = &raced[0];
    assert!(
        !raw_without_latch.contains("planned_past"),
        "request queued without a standing latch must omit planned_past: {raw_without_latch}"
    );

    run_batch(
        &store,
        &project,
        raced_batch,
        &config,
        || Ok(snapshot.clone()),
        |_| {},
    );
    let before_bytes = std::fs::read(verdicts_path(runtime)).unwrap();

    run_batch(&store, &project, raced_batch, &config, refresh_err, |_| {});
    assert_eq!(
        std::fs::read(verdicts_path(runtime)).unwrap(),
        before_bytes,
        "matching latch landed after producer pass must stay byte-identical on refresh Err"
    );

    let upgrade = queue_idle_batches(&snapshot, &store, &config, "build-2");
    assert_eq!(upgrade.len(), 1);
    let upgrade_batch = &upgrade[0].1;

    run_batch(
        &store,
        &project,
        upgrade_batch,
        &config,
        || Ok(snapshot.clone()),
        |_| {},
    );
    let after_upgrade_bytes = std::fs::read(verdicts_path(runtime)).unwrap();
    assert_ne!(after_upgrade_bytes, before_bytes);

    run_batch(
        &store,
        &project,
        upgrade_batch,
        &config,
        refresh_err,
        |_| {},
    );
    assert_eq!(
        std::fs::read(verdicts_path(runtime)).unwrap(),
        after_upgrade_bytes,
        "fresher latch landed after producer pass must stay byte-identical on refresh Err"
    );

    let legacy_path = batch_request_path(runtime);
    std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    let legacy_json = serde_json::json!({
        "workspace_id": store.paths().workspace_id,
        "build_id": "build-3",
        "requests": [{
            "kind": snapshot.agents[0].kind,
            "agent_id": snapshot.agents[0].agent_id,
            "pane_id": snapshot.agent_panes[0].pane_id,
            "root_pid": snapshot.agent_panes[0].pane_pid.unwrap(),
            "stage": "unload"
        }]
    });
    std::fs::write(&legacy_path, serde_json::to_vec(&legacy_json).unwrap()).unwrap();
    let legacy_batch = HibernateBatchRequest::take_file(&legacy_path).unwrap();
    run_batch(
        &store,
        &project,
        &legacy_batch,
        &config,
        refresh_err,
        |_| {},
    );
    assert_eq!(
        std::fs::read(verdicts_path(runtime)).unwrap(),
        after_upgrade_bytes,
        "legacy request lacking planned_past must preserve standing latch on refresh Err"
    );
}

#[test]
fn pid_changed_pre_plan_return_keeps_live_latch_and_backs_off_stale_latch() {
    let (_dir, project, store, config, snapshot_s1) = batch_fixture(1);
    let runtime = store.runtime_paths();

    let old_pid = snapshot_s1.agent_panes[0].pane_pid.unwrap();
    let new_pid = old_pid + 100;
    let mut snapshot_s2 = snapshot_s1.clone();
    std::sync::Arc::make_mut(&mut snapshot_s2.agent_panes)[0].pane_pid = Some(new_pid);
    std::sync::Arc::make_mut(&mut snapshot_s2.agents)[0]
        .pane
        .as_mut()
        .unwrap()
        .pane_pid = Some(new_pid);

    let s2_pass = queue_idle_batches(&snapshot_s2, &store, &config, "build-1");
    assert_eq!(s2_pass.len(), 1);
    run_batch(
        &store,
        &project,
        &s2_pass[0].1,
        &config,
        || Ok(snapshot_s2.clone()),
        |_| {},
    );
    let latch_recorded_at = read_verdicts(runtime)
        .get(&snapshot_s2.agents[0].kind, &snapshot_s2.agents[0].agent_id)
        .unwrap()
        .recorded_at;
    let before_bytes = std::fs::read(verdicts_path(runtime)).unwrap();

    let stale_s1_pass = queue_idle_batches(&snapshot_s1, &store, &config, "build-1");
    assert_eq!(stale_s1_pass.len(), 1);
    assert_eq!(stale_s1_pass[0].1.requests[0].root_pid, old_pid);
    assert_eq!(
        stale_s1_pass[0].1.requests[0].planned_past,
        Some(latch_recorded_at)
    );
    run_batch(
        &store,
        &project,
        &stale_s1_pass[0].1,
        &config,
        || Ok(snapshot_s2.clone()),
        |_| {},
    );
    assert_eq!(
        std::fs::read(verdicts_path(runtime)).unwrap(),
        before_bytes,
        "stale-snapshot pid-changed return must keep a latch that still suppresses the live pane"
    );

    let upgrade_s1_pass = queue_idle_batches(&snapshot_s1, &store, &config, "build-2");
    assert_eq!(upgrade_s1_pass.len(), 1);
    assert_eq!(
        upgrade_s1_pass[0].1.requests[0].planned_past,
        Some(latch_recorded_at)
    );
    run_batch(
        &store,
        &project,
        &upgrade_s1_pass[0].1,
        &config,
        || Ok(snapshot_s2.clone()),
        |_| {},
    );
    let verdict = read_verdicts(runtime)
        .get(&snapshot_s2.agents[0].kind, &snapshot_s2.agents[0].agent_id)
        .cloned();
    assert!(
        matches!(
            verdict,
            Some(StageVerdict {
                assisted_reason: Some(ref assisted),
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if assisted == &Hold::NoWrapper.reason()
        ),
        "pid-changed return whose latch is stale for the live pane too must back off to Transient: {verdict:?}"
    );
    assert!(
        queue_idle_batches(&snapshot_s1, &store, &config, "build-2").is_empty(),
        "backed-off stale latch must not re-queue on the next producer pass"
    );
}

#[test]
fn project_hibernation_leaves_stale_wake_marker_and_producer_prunes_it() {
    let (_dir, store, base_agent, _config) = decision_fixture();
    let runtime = store.runtime_paths();
    let now = jiff::Timestamp::now();

    let pane_stale: PaneId = "tmux:%91".parse().unwrap();
    let pane_active: PaneId = "tmux:%92".parse().unwrap();

    let mut agent_stale = base_agent.clone();
    agent_stale.agent_id = "sess-stale-wake".into();
    agent_stale.pane = Some(crate::pane::PaneRef::from_id(pane_stale.clone()));

    let mut agent_active = base_agent;
    agent_active.agent_id = "sess-active-wake".into();
    agent_active.pane = Some(crate::pane::PaneRef::from_id(pane_active.clone()));

    let stale_marker = WakePending {
        kind: agent_stale.kind.clone(),
        agent_id: agent_stale.agent_id.clone(),
        launch: None,
        pane_id: pane_stale.clone(),
        requested_at: now - WAKE_PENDING_HOLD_LIMIT - std::time::Duration::from_secs(60),
        stamped_at: None,
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
        automatic: false,
        restart: None,
    };
    let active_marker = WakePending {
        kind: agent_active.kind.clone(),
        agent_id: agent_active.agent_id.clone(),
        launch: None,
        pane_id: pane_active.clone(),
        requested_at: now,
        stamped_at: None,
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
        automatic: false,
        restart: None,
    };
    let stale_path = wake_pending_path(runtime, &pane_stale);
    let active_path = wake_pending_path(runtime, &pane_active);
    crate::disk::atomic::write_temp_then_rename_cache(&stale_path, &stale_marker).unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(&active_path, &active_marker).unwrap();

    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        store.paths().workspace_id.clone(),
        vec![agent_stale.clone(), agent_active.clone()],
        now,
    );
    project_hibernation(&mut snapshot, store.paths(), runtime);

    assert!(!snapshot.agents[0].hibernation_transition);
    assert!(snapshot.agents[1].hibernation_transition);
    assert!(
        stale_path.exists(),
        "project_hibernation must leave stale wake marker in place"
    );
    assert!(active_path.exists());
    assert!(active_wake_pending(runtime, &pane_stale, Some(&agent_stale), now).is_none());
    assert!(
        stale_path.exists(),
        "active_wake_pending must leave stale wake marker in place"
    );

    hibernate_idle_agents_with(
        &snapshot,
        store.paths(),
        runtime,
        &MachineConfig::default(),
        &SeatPolicy::default(),
        None,
        |_| false,
        |_| {},
    );

    assert!(
        !stale_path.exists(),
        "producer-side hibernate_idle_agents_with must prune stale wake marker"
    );
    assert!(
        active_path.exists(),
        "producer-side hibernate_idle_agents_with must keep active wake marker"
    );
}

#[test]
fn a_wake_into_a_fresh_session_reads_as_waking_until_that_session_registers() {
    let (_dir, store, base_agent, _config) = decision_fixture();
    let runtime = store.runtime_paths();
    let now = jiff::Timestamp::now();
    let stamped_at = now - std::time::Duration::from_secs(5);
    let pane: PaneId = "tmux:%90".parse().unwrap();
    let launch = AgentSessionId::from("launch_woken");
    stamp_wake_resumed(
        runtime,
        &pane,
        &base_agent.kind,
        &"sess-lost".into(),
        Some(&launch),
        stamped_at,
    );

    let mut reserved = base_agent;
    reserved.agent_id = "launch_fresh".into();
    reserved.launch_id = Some(launch.clone());
    reserved.launch_bound = true;
    reserved.pane = Some(crate::pane::PaneRef::from_id(pane.clone()));
    reserved.resumed_at = None;
    reserved.last_seen = now;
    let mut registered = reserved.clone();
    registered.agent_id = "sess-new".into();

    for (row, waking) in [(reserved, true), (registered, false)] {
        let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
            store.paths().workspace_id.clone(),
            vec![row.clone()],
            now,
        );
        project_hibernation(&mut snapshot, store.paths(), runtime);
        assert_eq!(
            snapshot.agents[0].hibernation_transition, waking,
            "{}",
            row.agent_id
        );
        assert_eq!(
            pane_hibernate_state(store.paths(), runtime, &pane, Some(&row), now)
                == PaneHibernateState::Resuming,
            waking,
            "{}",
            row.agent_id
        );
        prune_stale_wake_pending(runtime, &snapshot.agents, &snapshot.agent_panes, now);
        assert_eq!(
            read_wake_pending(runtime, &pane).is_some(),
            waking,
            "{}",
            row.agent_id
        );
    }
}

#[test]
fn prune_stale_wake_pending_pairs_by_pane_not_session_id() {
    let (_dir, store, base_agent, _config) = decision_fixture();
    let runtime = store.runtime_paths();
    let now = jiff::Timestamp::now();
    let stamped_at = now - std::time::Duration::from_secs(5);

    let pane_active: PaneId = "tmux:%93".parse().unwrap();
    let pane_ended_same_session: PaneId = "tmux:%94".parse().unwrap();
    let pane_replaced: PaneId = "tmux:%95".parse().unwrap();

    let mut ended_same_session = base_agent.clone();
    ended_same_session.agent_id = "sess-shared".into();
    ended_same_session.pane = Some(crate::pane::PaneRef::from_id(pane_ended_same_session));
    ended_same_session.ended_at = Some(now - std::time::Duration::from_secs(1));

    let mut live_same_session = base_agent.clone();
    live_same_session.agent_id = "sess-shared".into();
    live_same_session.pane = Some(crate::pane::PaneRef::from_id(pane_active.clone()));
    live_same_session.resumed_at = Some(stamped_at);
    live_same_session.last_seen = now;

    let mut replacement_occupant = base_agent;
    replacement_occupant.agent_id = "sess-replacement".into();
    replacement_occupant.pane = Some(crate::pane::PaneRef::from_id(pane_replaced.clone()));
    replacement_occupant.resumed_at = None;
    replacement_occupant.last_seen = now;

    let active_marker = WakePending {
        kind: live_same_session.kind.clone(),
        agent_id: live_same_session.agent_id.clone(),
        launch: None,
        pane_id: pane_active.clone(),
        requested_at: stamped_at,
        stamped_at: Some(stamped_at),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
        automatic: false,
        restart: None,
    };
    let stale_replaced_marker = WakePending {
        kind: replacement_occupant.kind.clone(),
        agent_id: "sess-old".into(),
        launch: None,
        pane_id: pane_replaced.clone(),
        requested_at: stamped_at,
        stamped_at: Some(stamped_at),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
        automatic: false,
        restart: None,
    };
    let active_path = wake_pending_path(runtime, &pane_active);
    let replaced_path = wake_pending_path(runtime, &pane_replaced);
    crate::disk::atomic::write_temp_then_rename_cache(&active_path, &active_marker).unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(&replaced_path, &stale_replaced_marker)
        .unwrap();

    assert!(active_wake_pending(runtime, &pane_active, Some(&live_same_session), now).is_some());
    assert!(
        active_wake_pending(runtime, &pane_replaced, Some(&replacement_occupant), now).is_none()
    );

    let snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        store.paths().workspace_id.clone(),
        vec![ended_same_session, live_same_session, replacement_occupant],
        now,
    );
    hibernate_idle_agents_with(
        &snapshot,
        store.paths(),
        runtime,
        &MachineConfig::default(),
        &SeatPolicy::default(),
        None,
        |_| false,
        |_| {},
    );

    assert!(
        active_path.exists(),
        "ended row sharing (kind, agent_id) on another pane must not prune active marker on pane_active"
    );
    assert!(
        !replaced_path.exists(),
        "stale marker must be pruned using the agent occupying pending.pane_id"
    );
}

#[test]
fn prune_stale_wake_pending_resolves_agent_panes_without_agent_pane_stamp() {
    let (_dir, store, base_agent, _config) = decision_fixture();
    let runtime = store.runtime_paths();
    let now = jiff::Timestamp::now();
    let stamped_at = now - std::time::Duration::from_secs(5);

    let pane_resumed: PaneId = "tmux:%96".parse().unwrap();
    let pane_rebound: PaneId = "tmux:%97".parse().unwrap();

    let mut resumed_via_agent_panes = base_agent.clone();
    resumed_via_agent_panes.agent_id = "sess-resumed-pane-map".into();
    resumed_via_agent_panes.pane = None;
    resumed_via_agent_panes.resumed_at = None;
    resumed_via_agent_panes.last_seen = now;

    let mut ended_on_rebound = base_agent.clone();
    ended_on_rebound.agent_id = "sess-ended-old".into();
    ended_on_rebound.pane = Some(crate::pane::PaneRef::from_id(pane_rebound.clone()));
    ended_on_rebound.ended_at = Some(now - std::time::Duration::from_secs(20));
    ended_on_rebound.last_seen = now - std::time::Duration::from_secs(20);

    let mut live_via_agent_panes = base_agent;
    live_via_agent_panes.agent_id = "sess-live-rebound".into();
    live_via_agent_panes.pane = None;
    live_via_agent_panes.resumed_at = Some(stamped_at);
    live_via_agent_panes.last_seen = now;

    let resumed_marker = WakePending {
        kind: resumed_via_agent_panes.kind.clone(),
        agent_id: resumed_via_agent_panes.agent_id.clone(),
        launch: None,
        pane_id: pane_resumed.clone(),
        requested_at: stamped_at,
        stamped_at: Some(stamped_at),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
        automatic: false,
        restart: None,
    };
    let rebound_marker = WakePending {
        kind: live_via_agent_panes.kind.clone(),
        agent_id: live_via_agent_panes.agent_id.clone(),
        launch: None,
        pane_id: pane_rebound.clone(),
        requested_at: stamped_at,
        stamped_at: Some(stamped_at),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
        automatic: false,
        restart: None,
    };
    let resumed_path = wake_pending_path(runtime, &pane_resumed);
    let rebound_path = wake_pending_path(runtime, &pane_rebound);
    crate::disk::atomic::write_temp_then_rename_cache(&resumed_path, &resumed_marker).unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(&rebound_path, &rebound_marker).unwrap();

    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        store.paths().workspace_id.clone(),
        vec![
            resumed_via_agent_panes.clone(),
            ended_on_rebound,
            live_via_agent_panes.clone(),
        ],
        now,
    );
    snapshot.agent_panes = std::sync::Arc::new(vec![
        crate::store::snapshot::PaneAgent {
            checkout: None,
            kind: resumed_via_agent_panes.kind.clone(),
            kind_ordinal: None,
            name: None,
            name_explicit: false,
            profile: None,
            role: None,
            channel: None,
            root_lane: false,
            lane: None,
            agent_id: Some(resumed_via_agent_panes.agent_id.clone()),
            pane_id: pane_resumed,
            pane_pid: None,
            worktree_path: None,
            worktree_branch: None,
        },
        crate::store::snapshot::PaneAgent {
            checkout: None,
            kind: live_via_agent_panes.kind.clone(),
            kind_ordinal: None,
            name: None,
            name_explicit: false,
            profile: None,
            role: None,
            channel: None,
            root_lane: false,
            lane: None,
            agent_id: Some(live_via_agent_panes.agent_id.clone()),
            pane_id: pane_rebound,
            pane_pid: None,
            worktree_path: None,
            worktree_branch: None,
        },
    ]);

    hibernate_idle_agents_with(
        &snapshot,
        store.paths(),
        runtime,
        &MachineConfig::default(),
        &SeatPolicy::default(),
        None,
        |_| false,
        |_| {},
    );

    assert!(
        !resumed_path.exists(),
        "stale marker for agent bound only via snapshot.agent_panes must be pruned"
    );
    assert!(
        rebound_path.exists(),
        "live agent bound via snapshot.agent_panes must keep its marker even when an ended agent still carries agent.pane"
    );

    let pane_race: PaneId = "tmux:%98".parse().unwrap();
    let stale_race_marker = WakePending {
        kind: live_via_agent_panes.kind.clone(),
        agent_id: live_via_agent_panes.agent_id.clone(),
        launch: None,
        pane_id: pane_race.clone(),
        requested_at: now - WAKE_PENDING_HOLD_LIMIT - std::time::Duration::from_secs(60),
        stamped_at: None,
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
        automatic: false,
        restart: None,
    };
    let fresh_race_marker = WakePending {
        requested_at: now,
        ..stale_race_marker.clone()
    };
    let race_path = wake_pending_path(runtime, &pane_race);
    crate::disk::atomic::write_temp_then_rename_cache(&race_path, &stale_race_marker).unwrap();

    prune_stale_wake_pending_with(
        runtime,
        &snapshot.agents,
        &snapshot.agent_panes,
        now,
        |path| {
            if path == race_path {
                crate::disk::atomic::write_temp_then_rename_cache(path, &fresh_race_marker)
                    .unwrap();
            }
        },
    );

    assert_eq!(
        read_wake_pending(runtime, &pane_race),
        Some(fresh_race_marker),
        "republished marker must not be unlinked by a concurrent stale-marker prune"
    );
}

#[test]
fn recorded_request_holds_hibernation_while_pings_and_esc_still_hibernate() {
    use crate::agents::{AgentContext, AgentStatus, TurnSettle, TurnSettleOutcome};

    let ts = |secs: i64| jiff::Timestamp::from_second(secs).unwrap();

    for status in [AgentStatus::Success, AgentStatus::Idle] {
        let (_dir, store, mut agent, policy) = decision_fixture();
        agent.status = status;
        agent.last_activity = ts(1_000);
        agent.turn_ended_at = Some(ts(1_000));
        agent.context = Some(AgentContext {
            recorded_request_at: Some(ts(1_050)),
            ..Default::default()
        });
        assert_eq!(
            check_common_holds(&store, &agent, &policy, false, 1_500),
            Some(Hold::Busy),
            "{status:?} with newer recorded request"
        );
        agent.context.as_mut().unwrap().recorded_request_at = None;
        assert_eq!(
            check_common_holds(&store, &agent, &policy, false, 1_500),
            None,
            "{status:?} without recorded request"
        );
    }

    let (_dir, store, mut closed_ping, policy) = decision_fixture();
    closed_ping.status = AgentStatus::Success;
    closed_ping.ping_opened_at = Some(ts(1_040));
    closed_ping.pinged_at = Some(ts(1_060));
    closed_ping.context = Some(AgentContext {
        recorded_request_at: Some(ts(1_050)),
        ..Default::default()
    });
    assert_eq!(
        check_common_holds(&store, &closed_ping, &policy, false, 1_500),
        None
    );

    let mut open_ping = closed_ping.clone();
    open_ping.ping_turn = true;
    open_ping.pinged_at = Some(ts(1_030));
    assert_eq!(
        check_common_holds(&store, &open_ping, &policy, false, 1_500),
        None
    );

    let mut lost_ping_close = closed_ping;
    lost_ping_close.ping_turn = true;
    lost_ping_close.pinged_at = None;
    assert_eq!(
        check_common_holds(&store, &lost_ping_close, &policy, false, 1_500),
        None
    );

    for status in [AgentStatus::Idle, AgentStatus::Success] {
        for dropped in [false, true] {
            let (_dir, store, mut agent, policy) = decision_fixture();
            agent.status = status;
            agent.last_activity = ts(1_000);
            agent.turn_ended_at = Some(ts(1_000));
            agent.context = Some(AgentContext {
                recorded_request_at: Some(ts(1_050)),
                settle: (!dropped)
                    .then_some(TurnSettle::new(ts(1_200), TurnSettleOutcome::Interrupted)),
                unstopped_rest_at: dropped.then_some(ts(1_200)),
                ..Default::default()
            });
            assert_eq!(
                check_common_holds(&store, &agent, &policy, false, 1_379),
                Some(Hold::Clock),
                "{status:?} dropped={dropped}"
            );
            assert_eq!(
                check_common_holds(&store, &agent, &policy, false, 1_380),
                None,
                "{status:?} dropped={dropped}"
            );
        }
    }
}

#[test]
fn agent_without_completed_turn_is_eligible_for_hibernation() {
    let mut agent = AgentState::stub("claude", "sess-no-turn", crate::agents::AgentStatus::Idle);
    agent.turn_ended_at = None;
    assert!(
        hibernate_cheap_eligible(&agent),
        "agents without a completed turn must be eligible for hibernation"
    );
}

#[test]
fn legacy_batch_file_unlinks_and_ignores_retired_stage_items() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("batch-legacy.json");
    let ws = WorkspaceId::from_project_root(dir.path());
    let payload = serde_json::json!({
        "workspace_id": ws,
        "requests": [
            {
                "kind": "claude",
                "agent_id": "a",
                "pane_id": "tmux:%1",
                "root_pid": 100,
                "stage": "freeze"
            },
            {
                "kind": "claude",
                "agent_id": "b",
                "pane_id": "tmux:%2",
                "root_pid": 200,
                "stage": "deepen"
            },
            {
                "kind": "claude",
                "agent_id": "c",
                "pane_id": "tmux:%3",
                "root_pid": 300,
                "stage": "unload"
            }
        ]
    });
    std::fs::write(&path, serde_json::to_vec(&payload).unwrap()).unwrap();
    let batch = HibernateBatchRequest::take_file(&path).unwrap();
    assert!(!path.exists(), "batch file must be unlinked");
    assert_eq!(batch.requests.len(), 1);
    assert_eq!(batch.requests[0].agent_id.as_str(), "c");
}

#[test]
fn room_remote_control_waiver_allows_hibernation_when_machine_enables_host() {
    let (dir, store, agent, _policy) = decision_fixture();
    let mut config = MachineConfig::default();
    config.agents.hibernate.enabled = Some(true);
    config.agents.hibernate.after = "3m".into();
    config.remote_control = toml::from_str("claude = true").unwrap();

    let unwaived = Policy::lenient(
        &config,
        &SeatPolicy::load(&config, None),
        &store.paths().workspace_record,
    );
    assert_eq!(
        check_common_holds(&store, &agent, &unwaived, false, 1_300),
        Some(Hold::RemoteControl),
    );

    let workspace = crate::ResolvedWorkspace {
        workspace_id: store.paths().workspace_id.clone(),
        project_root: dir.path().to_path_buf(),
        cwd_project_root: Some(dir.path().to_path_buf()),
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: dir.path().to_path_buf(),
        worktree_branch: None,
        session_name: "rimz-waived".into(),
        mux_hint: None,
    };
    store
        .set_room_birth_settings(
            &workspace,
            std::collections::BTreeSet::from([AgentKind::new_unchecked("claude")]),
            None,
        )
        .unwrap();

    let waived = Policy::lenient(
        &config,
        &SeatPolicy::load(&config, None),
        &store.paths().workspace_record,
    );
    assert_eq!(
        check_common_holds(&store, &agent, &waived, false, 1_300),
        None,
        "a room-level remote_control_off waiver must lift Hold::RemoteControl"
    );
}
