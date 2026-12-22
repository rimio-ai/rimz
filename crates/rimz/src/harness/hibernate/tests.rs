use super::*;

#[test]
fn schedule_blockers_offer_the_built_in_defaults() {
    for (after, deep_after, unload_after) in [
        ("invalid", "120m", "6h"),
        ("30m", "25h", "6h"),
        ("3h", "1h", "6h"),
        ("30m", "120m", "31d"),
        ("30m", "120m", "bad"),
    ] {
        let config = HibernateConfig {
            after: after.into(),
            deep_after: deep_after.into(),
            unload_after: unload_after.into(),
            ..Default::default()
        };
        let err = config
            .swap_schedule()
            .err()
            .or_else(|| config.unload_after().err())
            .unwrap();
        let blocker = crate::blocker::Blocker::from(err);
        let defaults = HibernateConfig::default();
        for (key, value) in [
            ("after", defaults.after),
            ("deep_after", defaults.deep_after),
            ("unload_after", defaults.unload_after),
        ] {
            let command = format!("rimz config set agents.hibernate.{key} {value}");
            assert!(
                blocker.fixes.iter().any(|fix| {
                    fix.command.as_deref() == Some(command.as_str())
                        && fix.surface == crate::blocker::Surface::Plain
                }),
                "{blocker:?}"
            );
        }
    }
}

#[test]
fn focus_consumer_wakes_both_backends_and_paces_repeated_events() {
    use crate::wakeup::events::SidebarEvent;
    for raw in ["tmux:%3", "zellij:terminal_3"] {
        let pane: PaneId = raw.parse().unwrap();
        let entry = crate::store::hibernate::Entry {
            kind: AgentKind::new_unchecked("claude"),
            agent_id: "session".into(),
            pane_id: pane.clone(),
            scope: PathBuf::new(),
            provider_pid: 10,
            frozen_at: jiff::Timestamp::UNIX_EPOCH,
            anon_at_freeze: 0,
            step: 0,
            wake_error: None,
            reclaimed_bytes: 0,
            stage: crate::store::hibernate::Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        };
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

fn decision_fixture() -> (tempfile::TempDir, Store, AgentState, Policy, ScopeView) {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("runtime")).unwrap();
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
    let uid = nix::unistd::Uid::current().as_raw();
    let scope = ScopeView {
        scope: ScopePath::from_cgroup(
            dir.path(),
            &format!(
                "0::/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{}test.scope",
                scope_prefix(&id)
            ),
        ),
        provider_pid: 10,
        members: vec![10, 11, 12],
        parents: [
            (10, ("claude".into(), 1)),
            (11, ("node".into(), 10)),
            (12, ("mcp".into(), 11)),
        ]
        .into(),
        focused: false,
    };
    (
        dir,
        store,
        agent,
        Policy::new(&config, &SeatPolicy::load(&config, None)).unwrap(),
        scope,
    )
}

#[test]
fn keep_warm_holds_hibernation_only_while_the_cache_can_stay_warm() {
    let (_dir, store, mut agent, _policy, scope) = decision_fixture();
    let mut config = MachineConfig::default();
    config.agents.hibernate.after = "3m".into();
    config.agents.profiles.0.insert(
        "warm".into(),
        toml::from_str("agent = 'claude'\nkeep-warm = '2h'").unwrap(),
    );
    let policy = Policy::new(&config, &SeatPolicy::load(&config, None)).unwrap();
    agent.profile = Some("warm".into());
    agent.turn_started_at = Some(agent.last_activity);
    agent.launch_depth = Some(1);
    assert_eq!(
        decision(&store, &agent, &policy, &scope, 1_180),
        Verdict::Hold(Hold::KeepWarm)
    );
    assert_eq!(
        decision(&store, &agent, &policy, &scope, 8_200),
        Verdict::Hibernate { idle_secs: 7_200 }
    );
}

#[test]
fn sync_waking_restarts_grace_for_a_queued_helper_and_recorded_pane() {
    for recorded in [false, true] {
        let (dir, store, mut agent, config, scope) = decision_fixture();
        let pane: PaneId = "tmux:%3".parse().unwrap();
        agent.pane = Some(crate::pane::PaneRef::from_id(pane.clone()));
        let path = scope.scope.as_ref().unwrap().as_path();
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("cgroup.freeze"), "1").unwrap();
        drop(
            crate::disk::lock::WorkspaceLock::acquire(&store.paths().lock_path("hibernate.lock"))
                .unwrap(),
        );
        if recorded {
            crate::store::hibernate::record(
                store.paths(),
                crate::store::hibernate::Entry {
                    kind: agent.kind.clone(),
                    agent_id: agent.agent_id.clone(),
                    pane_id: pane.clone(),
                    scope: path.into(),
                    provider_pid: 10,
                    frozen_at: agent.last_activity,
                    anon_at_freeze: 0,
                    step: 0,
                    wake_error: None,
                    reclaimed_bytes: 0,
                    stage: crate::store::hibernate::Stage::Swap,
                    unloaded_at: None,
                    wrapper_pid: None,
                    wrapper_start: None,
                },
            )
            .unwrap();
        }
        let now = jiff::Timestamp::now().as_second();
        let woken = super::wake::wake_pane_with_timeout(
            store.paths(),
            store.runtime_paths(),
            &pane,
            dir.path(),
            std::time::Duration::ZERO,
        )
        .unwrap();
        assert_eq!(
            matches!(woken, super::Woken::Thawed { .. }),
            recorded,
            "recorded={recorded}"
        );
        assert_eq!(
            decision(&store, &agent, &config, &scope, now),
            Verdict::Hold(Hold::WakeClock),
            "recorded={recorded}"
        );
        assert!(matches!(
            decision(&store, &agent, &config, &scope, now + 181),
            Verdict::Hibernate { .. }
        ));
    }
}

#[test]
fn focus_stamp_holds_since_wake_or_departure_but_a_turn_uses_the_rest_clock() {
    let (_dir, store, mut agent, config, scope) = decision_fixture();
    let pane: PaneId = "tmux:%3".parse().unwrap();
    agent.pane = Some(crate::pane::PaneRef::from_id(pane.clone()));
    crate::disk::atomic::write_temp_then_rename_cache(
        &wake_stamp_path(store.runtime_paths(), Some(&pane)),
        &serde_json::json!({"focus": "1970-01-01T00:20:00Z"}),
    )
    .unwrap();
    assert_eq!(
        decision(&store, &agent, &config, &scope, 1_209),
        Verdict::Hold(Hold::WakeClock)
    );
    assert!(matches!(
        decision(&store, &agent, &config, &scope, 1_210),
        Verdict::Hibernate { .. }
    ));
    crate::disk::atomic::write_temp_then_rename_cache(
        &store.runtime_paths().live_path("hibernate").join("focus.json"),
        &serde_json::json!({"focused": null, "departed": {pane.to_string(): "1970-01-01T00:21:40Z"}}),
    ).unwrap();
    assert_eq!(
        decision(&store, &agent, &config, &scope, 1_309),
        Verdict::Hold(Hold::WakeClock)
    );
    assert!(matches!(
        decision(&store, &agent, &config, &scope, 1_310),
        Verdict::Hibernate { .. }
    ));
    agent.last_activity = jiff::Timestamp::from_second(1_305).unwrap();
    agent.turn_ended_at = Some(agent.last_activity);
    assert_eq!(
        decision(&store, &agent, &config, &scope, 1_310),
        Verdict::Hold(Hold::Clock)
    );
    assert_eq!(
        decision(&store, &agent, &config, &scope, 1_484),
        Verdict::Hold(Hold::Clock)
    );
    assert!(matches!(
        decision(&store, &agent, &config, &scope, 1_485),
        Verdict::Hibernate { .. }
    ));
}

#[test]
fn bare_pane_and_workspace_stamps_hold_the_full_after() {
    for workspace in [false, true] {
        let (_dir, store, mut agent, config, scope) = decision_fixture();
        let pane: PaneId = "tmux:%3".parse().unwrap();
        agent.pane = Some(crate::pane::PaneRef::from_id(pane.clone()));
        crate::disk::atomic::write_temp_then_rename_cache(
            &wake_stamp_path(store.runtime_paths(), (!workspace).then_some(&pane)),
            &jiff::Timestamp::from_second(1_200).unwrap(),
        )
        .unwrap();
        assert_eq!(
            decision(&store, &agent, &config, &scope, 1_379),
            Verdict::Hold(Hold::WakeClock)
        );
        assert!(matches!(
            decision(&store, &agent, &config, &scope, 1_380),
            Verdict::Hibernate { .. }
        ));
    }
}

#[test]
fn provider_scope_descends_past_unscoped_exec_wrapper() {
    let (_dir, store, _agent, _policy, view) = decision_fixture();
    let workspace = &store.paths().workspace_id;
    let scope = view.scope.unwrap();
    // Process classification recognizes both `rimz agents exec claude` and Claude.
    let provider = |pid| matches!(pid, 10 | 20).then_some(pid);
    let scope_of = |pid| (pid == 20).then(|| scope.clone());
    let children = |pid| if pid == 10 { vec![20] } else { vec![] };
    let cmdline = |pid| matches!(pid, 20 | 30).then(|| "claude".to_owned());
    assert_eq!(
        scoped_provider(10, workspace, &provider, &scope_of, &children, &cmdline),
        Some((20, scope.clone())),
        "an unscoped exec wrapper must not hide its scoped provider"
    );
    assert_eq!(
        scoped_provider(20, workspace, &provider, &scope_of, &children, &cmdline),
        Some((20, scope.clone()))
    );
    assert!(
        scoped_provider(
            10,
            workspace,
            &provider,
            &scope_of,
            &|_| vec![20, 30],
            &cmdline
        )
        .is_none()
    );
    assert!(scoped_provider(10, workspace, &provider, &|_| None, &children, &cmdline).is_none());
}

#[test]
fn provider_scope_descends_past_a_scope_inherited_from_another_room() {
    let (dir, store, _agent, _policy, view) = decision_fixture();
    let workspace = &store.paths().workspace_id;
    let own = view.scope.unwrap();
    let uid = nix::unistd::Uid::current().as_raw();
    let other = WorkspaceId::from_project_root(&dir.path().join("other"));
    let inherited = ScopePath::from_cgroup(
        dir.path(),
        &format!(
            "0::/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{}outer.scope",
            scope_prefix(&other)
        ),
    )
    .unwrap();
    // The exec wrapper runs in the mux server's cgroup, inherited from the
    // agent pane that started this room's server.
    let provider = |pid| matches!(pid, 10 | 20).then_some(pid);
    let scope_of = |pid| match pid {
        10 => Some(inherited.clone()),
        20 => Some(own.clone()),
        _ => None,
    };
    let cmdline = |pid| matches!(pid, 20 | 30).then(|| "claude".to_owned());
    assert_eq!(
        scoped_provider(
            10,
            workspace,
            &provider,
            &scope_of,
            &|pid| if pid == 10 { vec![20] } else { vec![] },
            &cmdline,
        ),
        Some((20, own.clone())),
        "another room's agent scope must not hide the provider's own"
    );
    for children in [vec![], vec![20, 30]] {
        assert!(
            scoped_provider(
                10,
                workspace,
                &provider,
                &scope_of,
                &|_| children.clone(),
                &cmdline,
            )
            .is_none(),
            "a foreign scope is never returned"
        );
    }
}

const DUTY: &str = r#"/home/me/.cargo/bin/rimz agents supervise-duty --request {"duty":"compact"}"#;
const DRAINER: &str = "/home/me/.cargo/bin/rimz hooks drain --project-root /repo";

fn exec_wrapper(kind: &str) -> String {
    format!(
        "/home/me/.cargo/bin/rimz agents exec {kind} --request-file \
         /runtime/live/prompt/exec.digest.json"
    )
}

#[test]
fn provider_scope_skips_helpers_and_command_line_less_children() {
    let (_dir, store, _agent, _policy, view) = decision_fixture();
    let workspace = &store.paths().workspace_id;
    let scope = view.scope.unwrap();
    let wrapper = exec_wrapper("claude");
    let provider = |pid| matches!(pid, 10 | 20).then_some(pid);
    let scope_of = |pid| (pid == 20).then(|| scope.clone());
    let siblings: &[&[(u32, Option<&str>)]] = &[
        &[(30, Some(DUTY))],
        &[(30, Some(DRAINER))],
        &[(30, Some(""))],
        &[(30, None)],
        &[
            (30, Some(DUTY)),
            (40, Some(DRAINER)),
            (50, Some("")),
            (60, None),
        ],
    ];
    let mut found = Vec::new();
    for siblings in siblings {
        let mut children = vec![20];
        children.extend(siblings.iter().map(|(pid, _)| *pid));
        let cmdline = |pid| match pid {
            10 => Some(wrapper.clone()),
            20 => Some("claude".to_owned()),
            _ => siblings
                .iter()
                .find(|(child, _)| *child == pid)
                .and_then(|(_, command)| command.map(str::to_owned)),
        };
        for reverse in [false, true] {
            if reverse {
                children.reverse();
            }
            found.push(scoped_provider(
                10,
                workspace,
                &provider,
                &scope_of,
                &|pid| if pid == 10 { children.clone() } else { vec![] },
                &cmdline,
            ));
        }
    }
    assert_eq!(found, vec![Some((20, scope)); siblings.len() * 2]);
}

#[test]
fn provider_scope_abstains_between_real_candidates_with_helpers() {
    let (_dir, store, _agent, _policy, view) = decision_fixture();
    let workspace = &store.paths().workspace_id;
    let scope = view.scope.unwrap();
    let wrapper = exec_wrapper("claude");
    let provider = |pid| matches!(pid, 10 | 20).then_some(pid);
    let scope_of = |pid| (pid == 20).then(|| scope.clone());
    let mut found = Vec::new();
    for sibling in ["make test", "claude --resume other-session"] {
        let cmdline = |pid| match pid {
            10 => Some(wrapper.clone()),
            20 => Some("claude".to_owned()),
            30 => Some(sibling.to_owned()),
            40 => Some(DUTY.to_owned()),
            _ => None,
        };
        for children in [vec![20, 30, 40], vec![40, 30, 20]] {
            found.push(scoped_provider(
                10,
                workspace,
                &provider,
                &scope_of,
                &|pid| if pid == 10 { children.clone() } else { vec![] },
                &cmdline,
            ));
        }
    }
    assert_eq!(found, vec![None; 4]);
}

#[test]
fn provider_scope_descends_through_nested_exec_wrapper_beside_helper() {
    let (_dir, store, _agent, _policy, view) = decision_fixture();
    let workspace = &store.paths().workspace_id;
    let scope = view.scope.unwrap();
    let wrapper = exec_wrapper("qwen");
    let provider = |pid| matches!(pid, 10 | 20 | 30).then_some(pid);
    let scope_of = |pid| (pid == 30).then(|| scope.clone());
    let cmdline = |pid| match pid {
        10 | 20 => Some(wrapper.clone()),
        30 => Some("qwen --resume session".to_owned()),
        40 => Some(DUTY.to_owned()),
        _ => None,
    };
    let children = |pid| match pid {
        10 => vec![20, 40],
        20 => vec![30],
        _ => vec![],
    };
    assert_eq!(
        scoped_provider(10, workspace, &provider, &scope_of, &children, &cmdline),
        Some((30, scope))
    );
}

fn decision(
    store: &Store,
    agent: &AgentState,
    config: &Policy,
    scope: &ScopeView,
    now: i64,
) -> Verdict {
    decide(
        store,
        agent,
        config,
        jiff::Timestamp::from_second(now).unwrap(),
        scope,
    )
    .unwrap()
}

#[test]
fn provider_ancestors_are_owned_but_their_other_children_are_foreign() {
    let (_dir, store, agent, config, mut scope) = decision_fixture();
    scope.members = vec![8, 9, 10, 11, 12];
    scope.parents.insert(8, ("bwrap".into(), 1));
    scope.parents.insert(9, ("sh".into(), 8));
    scope.parents.insert(10, ("claude".into(), 9));
    assert_eq!(
        decision(&store, &agent, &config, &scope, 1_180),
        Verdict::Hibernate { idle_secs: 180 }
    );
    scope.members.push(13);
    scope.parents.insert(13, ("foreign".into(), 9));
    assert_eq!(
        decision(&store, &agent, &config, &scope, 1_180),
        Verdict::Hold(Hold::ForeignProcess {
            pid: 13,
            comm: "foreign".into()
        })
    );
}

#[test]
fn decision_requires_unfocused_scope_and_provider_membership() {
    let (_dir, store, agent, config, clear) = decision_fixture();
    let ready = Verdict::Hibernate { idle_secs: 180 };
    assert_eq!(decision(&store, &agent, &config, &clear, 1_180), ready);
    for (expected, changed) in [
        (
            Hold::Focused,
            ScopeView {
                focused: true,
                ..clear.clone()
            },
        ),
        (
            Hold::NoScope,
            ScopeView {
                scope: None,
                ..clear.clone()
            },
        ),
        (
            Hold::NoScope,
            ScopeView {
                members: vec![],
                ..clear.clone()
            },
        ),
        (
            Hold::NoScope,
            ScopeView {
                members: vec![11, 12],
                ..clear.clone()
            },
        ),
    ] {
        assert_eq!(
            decision(&store, &agent, &config, &changed, 1_180),
            Verdict::Hold(expected)
        );
        assert_eq!(decision(&store, &agent, &config, &clear, 1_180), ready);
    }
    let mut foreign = clear.clone();
    foreign.parents.insert(12, ("server".into(), 1));
    assert_eq!(
        decision(&store, &agent, &config, &foreign, 1_180),
        Verdict::Hold(Hold::ForeignProcess {
            pid: 12,
            comm: "server".into()
        })
    );
    assert_eq!(
        decision(&store, &agent, &config, &clear, 1_179),
        Verdict::Hold(Hold::Clock)
    );
    let mut remote = config;
    remote.remote_control = toml::from_str("claude = true").unwrap();
    assert_eq!(
        decision(&store, &agent, &remote, &clear, 1_180),
        Verdict::Hold(Hold::RemoteControl)
    );
    remote.remote_control = RemoteControlConfig::default();
    assert_eq!(decision(&store, &agent, &remote, &clear, 1_180), ready);
}

#[test]
fn decision_rejects_each_busy_rollup_term_but_not_team_seats() {
    let (_dir, store, clear, config, scope) = decision_fixture();
    let ready = Verdict::Hibernate { idle_secs: 180 };
    assert_eq!(decision(&store, &clear, &config, &scope, 1_180), ready);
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
            decision(&store, &agent, &config, &scope, 1_180),
            Verdict::Hold(expected.clone())
        );
        assert_eq!(decision(&store, &clear, &config, &scope, 1_180), ready);
    }
    let mut seat = clear.clone();
    seat.team = Some("forge".into());
    assert_eq!(decision(&store, &seat, &config, &scope, 1_180), ready);
}

#[test]
fn messages_and_wakes_hold_only_until_terminal() {
    use crate::store::message::{
        DeliveryGate, HarnessNotice, MessageRecord, MessageSender, MessageStatus,
    };
    for wake in [false, true] {
        for status in [MessageStatus::Queued, MessageStatus::Delivered] {
            let (_dir, store, agent, config, scope) = decision_fixture();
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
            let expected = if status.is_terminal() {
                Verdict::Hibernate { idle_secs: 180 }
            } else if wake {
                Verdict::Hold(Hold::Owed(super::super::owed::OwedWake::WakeInFlight))
            } else {
                // A person's prompt on its way is owed before it is a bare message.
                Verdict::Hold(Hold::Owed(super::super::owed::OwedWake::Message))
            };
            assert_eq!(decision(&store, &agent, &config, &scope, 1_180), expected);
        }
    }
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

#[test]
fn open_runs_hold_only_until_terminal() {
    use crate::store::run::{RunRecord, RunStatus};

    type RunBuilder = fn(&mut AgentState, &Path, &WorkspaceId) -> Vec<RunRecord>;

    let cases: [(&str, RunBuilder, Verdict); 9] = [
        (
            "turn_running_bound",
            |agent, root, ws| {
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .agent_id(agent.agent_id.clone())
                        .build(),
                ]
            },
            Verdict::Hold(Hold::OpenRun),
        ),
        (
            "turn_running_launch_id_only",
            |agent, root, ws| {
                agent.launch_id = Some("launch_turn".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Pending)
                        .launch_id("launch_turn")
                        .build(),
                ]
            },
            Verdict::Hold(Hold::OpenRun),
        ),
        (
            "turn_completed",
            |agent, root, ws| {
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Completed)
                        .agent_id(agent.agent_id.clone())
                        .build(),
                ]
            },
            Verdict::Hibernate { idle_secs: 180 },
        ),
        (
            "session_pending_workflow_launch_id_only",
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
            Verdict::Hibernate { idle_secs: 180 },
        ),
        (
            "session_running_workflow_bound",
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
            Verdict::Hibernate { idle_secs: 180 },
        ),
        (
            "session_running_cross_kind_rebound",
            |agent, root, ws| {
                agent.name = Some("step".into());
                agent.launch_id = Some("launch_step".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .kind("codex")
                        .session()
                        .workflow_step("step", "launch_step")
                        .agent_id("prior-session")
                        .build(),
                ]
            },
            Verdict::Hibernate { idle_secs: 180 },
        ),
        (
            "session_running_team_and_peer_matches",
            |agent, root, ws| {
                agent.launch_id = Some("launch_team".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .session()
                        .team("launch_team", "forge#feat-a")
                        .build(),
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .session()
                        .peer("launch_team")
                        .build(),
                ]
            },
            Verdict::Hibernate { idle_secs: 180 },
        ),
        (
            "session_completed",
            |agent, root, ws| {
                agent.launch_id = Some("launch_step".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Completed)
                        .session()
                        .launch_id("launch_step")
                        .agent_id(agent.agent_id.clone())
                        .build(),
                ]
            },
            Verdict::Hibernate { idle_secs: 180 },
        ),
        (
            "session_plus_open_turn",
            |agent, root, ws| {
                agent.launch_id = Some("launch_step".into());
                vec![
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .session()
                        .launch_id("launch_step")
                        .workflow_pin()
                        .build(),
                    TestRun::new(ws, &agent.kind, root, RunStatus::Running)
                        .peer("launch_step")
                        .build(),
                ]
            },
            Verdict::Hold(Hold::OpenRun),
        ),
    ];

    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (name, build_runs, want) in cases {
        let (dir, store, mut agent, config, scope) = decision_fixture();
        for run in build_runs(&mut agent, dir.path(), &store.paths().workspace_id) {
            super::super::run::create(store.paths(), &run).unwrap();
        }
        actual.push((name, decision(&store, &agent, &config, &scope, 1_180)));
        expected.push((name, want));
    }
    assert_eq!(actual, expected);

    let (dir, store, mut agent, config, scope) = decision_fixture();
    agent.launch_id = Some("launch_deepen".into());
    let session_run = TestRun::new(
        &store.paths().workspace_id,
        &agent.kind,
        dir.path(),
        RunStatus::Running,
    )
    .session()
    .launch_id("launch_deepen")
    .build();
    super::super::run::create(store.paths(), &session_run).unwrap();
    crate::store::hibernate::record(
        store.paths(),
        crate::store::hibernate::Entry {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: "tmux:%3".parse().unwrap(),
            scope: scope.scope.as_ref().unwrap().as_path().to_owned(),
            provider_pid: scope.provider_pid,
            frozen_at: jiff::Timestamp::from_second(1_180).unwrap(),
            anon_at_freeze: 600,
            step: 0,
            wake_error: None,
            reclaimed_bytes: 300,
            stage: crate::store::hibernate::Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    assert_eq!(
        decision(&store, &agent, &config, &scope, 1_180 + 1_800),
        Verdict::Deepen {
            step: 1,
            idle_secs: 1_980,
        }
    );
}

#[test]
fn open_raised_ask_holds_hibernation_until_closed() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::ids::AskId;
    use crate::store::raised::{self, Entry};

    let (_dir, store, agent, config, scope) = decision_fixture();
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

    let now = jiff::Timestamp::now();
    raised::raise(
        store.paths(),
        Entry {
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
    assert_eq!(
        decision(&store, &agent, &config, &scope, 1_180),
        Verdict::Hold(Hold::Owed(super::super::owed::OwedWake::Ask)),
    );
    assert_eq!(
        Hold::Owed(super::super::owed::OwedWake::Ask).reason(),
        "agent has pending raised ask owed"
    );

    raised::withdraw(store.paths(), &agent.kind, &agent.agent_id, None).unwrap();
    assert_eq!(
        decision(&store, &agent, &config, &scope, 1_180),
        Verdict::Hibernate { idle_secs: 180 }
    );
}

#[test]
fn producer_requires_unfocused_due_pane_and_paces_without_recording() {
    let (_dir, store, agent, _policy, _scope) = decision_fixture();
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
    std::sync::Arc::make_mut(&mut snapshot.agent_panes).push(crate::store::snapshot::PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: agent.kind.clone(),
        kind_ordinal: None,
        name: None,
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: Some(agent.agent_id.clone()),
        pane_id: pane.clone(),
        pane_pid: Some(42),
        worktree_path: None,
        worktree_branch: None,
    });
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
    assert!(
        spawned(&snapshot).is_empty(),
        "missing admission must not spawn a freezer"
    );
    let path = runtime.live_path("hibernate").join("admission.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "invalid").unwrap();
    assert!(
        spawned(&snapshot).is_empty(),
        "unreadable admission must not spawn a freezer"
    );
    crate::disk::atomic::write_temp_then_rename_cache(
        &path,
        &Admission {
            available: true,
            reason: None,
            unload_available: true,
            unload_reason: None,
        },
    )
    .unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(
        &wake_stamp_path(runtime, Some(&pane)),
        &serde_json::json!({"focus": "1970-01-01T00:19:35Z"}),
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
    assert_eq!(batches[0].requests[0].stage, BatchStage::Freeze);
    assert!(
        !verdicts_path(runtime).exists(),
        "producer must write no verdict file"
    );
    snapshot.now = jiff::Timestamp::from_second(1_230).unwrap();
    snapshot.focused_pane = Some(pane.clone());
    assert!(spawned(&snapshot).is_empty());
    snapshot.focused_pane = None;
    assert!(
        spawned(&snapshot).is_empty(),
        "leaving starts the focus grace"
    );
    snapshot.now = jiff::Timestamp::from_second(1_240).unwrap();
    let batches = spawned(&snapshot);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].requests.len(), 1);
    assert_eq!(batches[0].requests[0].pane_id, pane);
    assert_eq!(batches[0].requests[0].root_pid, 42);
    assert_eq!(batches[0].requests[0].stage, BatchStage::Freeze);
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
        crate::store::hibernate::Entry {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: pane,
            scope: PathBuf::from("/sys/fs/cgroup/rimz-test.scope"),
            provider_pid: 42,
            frozen_at: snapshot.now,
            anon_at_freeze: 600,
            step: 0,
            wake_error: None,
            reclaimed_bytes: 300,
            stage: crate::store::hibernate::Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    std::sync::Arc::make_mut(&mut snapshot.agents)[0].status = crate::agents::AgentStatus::Sleeping;
    snapshot.now = jiff::Timestamp::from_second(3039).unwrap();
    assert!(spawned(&snapshot).is_empty());
    snapshot.now = jiff::Timestamp::from_second(3040).unwrap();
    let batches = spawned(&snapshot);
    assert_eq!(
        batches.len(),
        1,
        "recorded agents deepen even with a sleeping status"
    );
    assert_eq!(batches[0].requests[0].stage, BatchStage::Deepen);
    assert!(
        !verdicts_path(runtime).exists(),
        "producer deepening pass must write no verdict file"
    );
}

#[test]
fn decision_does_not_refreeze_a_recorded_session() {
    let (_dir, store, agent, config, scope) = decision_fixture();
    assert_eq!(
        decision(&store, &agent, &config, &scope, 1_180),
        Verdict::Hibernate { idle_secs: 180 }
    );
    crate::store::hibernate::record(
        store.paths(),
        crate::store::hibernate::Entry {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: "tmux:%3".parse().unwrap(),
            scope: scope.scope.as_ref().unwrap().as_path().into(),
            provider_pid: 10,
            frozen_at: agent.last_activity,
            anon_at_freeze: 0,
            step: 0,
            wake_error: None,
            reclaimed_bytes: 100,
            stage: crate::store::hibernate::Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    assert_eq!(
        decision(&store, &agent, &config, &scope, 1_180),
        Verdict::Hold(Hold::AlreadyHibernating)
    );
    assert_eq!(
        decision(&store, &agent, &config, &scope, 2_799),
        Verdict::Hold(Hold::AlreadyHibernating)
    );
    assert_eq!(
        decision(&store, &agent, &config, &scope, 2_800),
        Verdict::Deepen {
            step: 1,
            idle_secs: 1800
        }
    );
    crate::store::hibernate::withdraw(store.paths(), &agent.kind, &agent.agent_id).unwrap();
    assert_eq!(
        decision(&store, &agent, &config, &scope, 1_180),
        Verdict::Hibernate { idle_secs: 180 }
    );
}

#[test]
fn producer_repairs_lost_focus_events_and_focus_during_freeze() {
    for raw in ["tmux:%3", "zellij:terminal_3"] {
        let (_dir, store, agent, _policy, scope) = decision_fixture();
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
                |_| panic!("focused pane must not freeze"),
                |pane| wakes.push(pane.clone()),
            );
        };
        produce(&snapshot);
        crate::store::hibernate::record(
            store.paths(),
            crate::store::hibernate::Entry {
                kind: agent.kind,
                agent_id: agent.agent_id,
                pane_id: pane.clone(),
                scope: scope.scope.unwrap().as_path().into(),
                provider_pid: 10,
                frozen_at: snapshot.now,
                anon_at_freeze: 0,
                step: 0,
                wake_error: None,
                reclaimed_bytes: 0,
                stage: crate::store::hibernate::Stage::Swap,
                unloaded_at: None,
                wrapper_pid: None,
                wrapper_start: None,
            },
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
            |_| panic!("disabled hibernation must not freeze"),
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
        let trail = read_focus_trail(store.runtime_paths());
        assert_eq!(trail.departed.get(&pane), Some(&snapshot.now));
    }
}

#[test]
fn producer_trails_departures_only_on_focus_changes_even_when_disabled() {
    for raw in ["tmux:%3", "zellij:terminal_3"] {
        let (_dir, store, agent, _policy, _scope) = decision_fixture();
        let pane: PaneId = raw.parse().unwrap();
        let mut config = MachineConfig::default();
        config.agents.hibernate.enabled = Some(false);
        let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
            store.paths().workspace_id.clone(),
            vec![agent],
            jiff::Timestamp::from_second(1_180).unwrap(),
        );
        let produce = |snapshot: &crate::store::snapshot::SidebarSnapshot| {
            hibernate_idle_agents_with(
                snapshot,
                store.paths(),
                store.runtime_paths(),
                &config,
                &SeatPolicy::default(),
                Some("build-1"),
                |_| panic!("disabled"),
                |_| {},
            );
        };
        snapshot.focused_pane = Some(pane.clone());
        produce(&snapshot);
        let path = store
            .runtime_paths()
            .live_path("hibernate")
            .join("focus.json");
        let first =
            std::fs::read(&path).expect("producer must publish focus trail before admission");
        snapshot.now = jiff::Timestamp::from_second(1_190).unwrap();
        produce(&snapshot);
        assert_eq!(std::fs::read(&path).unwrap(), first);
        snapshot.focused_pane = None;
        produce(&snapshot);
        let trail: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(trail["departed"][pane.to_string()], "1970-01-01T00:19:50Z");
    }
}

#[test]
fn record_projection_clears_stale_state_and_preserves_real_status() {
    let (_dir, store, agent, _config, scope) = decision_fixture();
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        store.paths().workspace_id.clone(),
        vec![agent.clone()],
        agent.last_activity,
    );
    crate::store::hibernate::record(
        store.paths(),
        crate::store::hibernate::Entry {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: "tmux:%3".parse().unwrap(),
            scope: scope.scope.unwrap().as_path().into(),
            provider_pid: 10,
            frozen_at: agent.last_activity,
            anon_at_freeze: 0,
            step: 0,
            wake_error: None,
            reclaimed_bytes: 200,
            stage: crate::store::hibernate::Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        },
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
    let (_dir, _store, agent, _config, scope) = decision_fixture();
    let entries = [crate::store::hibernate::Entry {
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        pane_id: "tmux:%3".parse().unwrap(),
        scope: scope.scope.unwrap().as_path().into(),
        provider_pid: 10,
        frozen_at: agent.last_activity,
        anon_at_freeze: 0,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 200,
        stage: crate::store::hibernate::Stage::Swap,
        unloaded_at: None,
        wrapper_pid: None,
        wrapper_start: None,
    }];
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

struct FakeHost {
    root: tempfile::TempDir,
    missing: Option<&'static str>,
    linux: bool,
}

impl FakeHost {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let slice = root.path().join("app.slice");
        std::fs::create_dir(&slice).unwrap();
        std::fs::write(slice.join("cgroup.controllers"), "cpu memory pids\n").unwrap();
        std::fs::write(slice.join("cgroup.freeze"), "0\n").unwrap();
        std::fs::write(slice.join("memory.reclaim"), "").unwrap();
        std::fs::write(slice.join("memory.swap.max"), "max\n").unwrap();
        std::fs::write(root.path().join("memory.swap.max"), "max\n").unwrap();
        Self {
            root,
            missing: None,
            linux: true,
        }
    }
}

impl Host for FakeHost {
    fn is_linux(&self) -> bool {
        self.linux
    }
    fn systemd_run(&self) -> bool {
        self.missing != Some("systemd-run")
    }
    fn manager(&self) -> bool {
        self.missing != Some("user manager")
    }
    fn app_slice(&self) -> Result<PathBuf, String> {
        Ok(self.root.path().join("app.slice"))
    }
    fn root(&self) -> &Path {
        self.root.path()
    }
    fn writable(&self, path: &Path) -> bool {
        path.exists()
            && self.missing != path.file_name().and_then(|name| name.to_str())
            && !(self.missing == Some("memory controller") && path.is_dir())
    }
    fn read(&self, path: &Path) -> std::io::Result<String> {
        if path == Path::new("/proc/meminfo") {
            let swap = if self.missing == Some("swap") { 0 } else { 100 };
            return Ok(format!(
                "MemTotal: 100 kB\nMemAvailable: 50 kB\nSwapTotal: {swap} kB\nSwapFree: 20 kB\n"
            ));
        }
        std::fs::read_to_string(path)
    }
}

#[test]
fn preflight_checks_each_precondition_and_ends_errors_with_fixes() {
    let config = HibernateConfig {
        enabled: Some(true),
        ..Default::default()
    };
    for (name, fix) in [
        (
            "systemd-run",
            "install systemd or set agents.hibernate.enabled = false",
        ),
        (
            "user manager",
            "run loginctl enable-linger <user> or log in through a systemd session, or, when XDG_RUNTIME_DIR is unset or overridden (an SSH login, a sandbox), export XDG_RUNTIME_DIR=/run/user/$(id -u)",
        ),
        (
            "memory controller",
            "enable delegation with systemctl edit user@.service and Delegate=memory pids cpu",
        ),
        (
            "swap",
            "add zram, zswap or a swapfile; in a container, allow swap",
        ),
        ("swap limit", "raise the ancestor memory.swap.max limit"),
        (
            "cgroup.freeze",
            "enable writable cgroup-v2 freezer delegation or set agents.hibernate.enabled = false",
        ),
        (
            "memory.reclaim",
            "use Linux 5.19 or newer with writable memory controller delegation or set agents.hibernate.enabled = false",
        ),
    ] {
        let mut host = FakeHost::new();
        host.missing = Some(name);
        if name == "swap limit" {
            std::fs::write(host.root.path().join("memory.swap.max"), "0\n").unwrap();
        }
        let report = inspect_with(&config, &host);
        let failures: Vec<_> = report
            .checks
            .iter()
            .filter(|check| matches!(check.status, CheckStatus::Warning))
            .collect();
        assert_eq!(failures.len(), 1, "{name}: {report:?}");
        assert_eq!(failures[0].name, name);
        assert!(failures[0].detail.ends_with(fix), "{report:?}");
        if matches!(name, "cgroup.freeze" | "memory.reclaim") {
            assert_eq!(failures[0].fix, Some(fix));
            assert_eq!(
                failures[0].summary.as_deref(),
                Some(format!("{name} is absent or unwritable").as_str())
            );
        }
    }
    let host = FakeHost::new();
    let report = inspect_with(&config, &host);
    assert_eq!(report.checks.len(), 7);
    assert!(
        report
            .checks
            .iter()
            .all(|check| matches!(check.status, CheckStatus::Ok))
    );
}

#[test]
fn disabled_preflight_does_not_probe() {
    struct NoHost;
    impl Host for NoHost {
        fn systemd_run(&self) -> bool {
            panic!("disabled probe")
        }
        fn manager(&self) -> bool {
            panic!("disabled probe")
        }
        fn app_slice(&self) -> Result<PathBuf, String> {
            panic!("disabled probe")
        }
        fn read(&self, _: &Path) -> std::io::Result<String> {
            panic!("disabled probe")
        }
        fn writable(&self, _: &Path) -> bool {
            panic!("disabled probe")
        }
        fn root(&self) -> &Path {
            panic!("disabled probe")
        }
    }
    let report = inspect_with(
        &HibernateConfig {
            enabled: Some(false),
            ..Default::default()
        },
        &NoHost,
    );
    assert!(report.checks.is_empty());
    assert_eq!(
        report.skipped.as_deref(),
        Some(if cfg!(target_os = "linux") {
            "disabled"
        } else {
            "Linux cgroup freezing is unavailable"
        })
    );
}

#[test]
fn admission_publishes_unavailable_for_a_bad_schedule() {
    let (_dir, store, _, _, _) = decision_fixture();
    let runtime = store.runtime_paths();
    let mut host = FakeHost::new();
    let mut config = HibernateConfig::default();
    assert!(!Admission::read(runtime).available);
    let admitted = admit_with(&config, &host).unwrap();
    assert!(admitted.available);
    assert!(
        !runtime
            .live_path("hibernate")
            .join("admission.json")
            .exists(),
        "probing must not publish before birth"
    );
    admitted.publish(runtime).unwrap();
    assert!(Admission::read(runtime).available);
    host.missing = Some("swap");
    let skipped = admit_with(&config, &host).unwrap();
    skipped.publish(runtime).unwrap();
    assert!(!skipped.available);
    assert!(
        skipped
            .reason
            .as_deref()
            .unwrap()
            .contains("swap is absent")
    );
    assert_eq!(Admission::read(runtime).reason, skipped.reason);
    config.enabled = Some(false);
    assert_eq!(
        admit_with(&config, &host).unwrap().reason.as_deref(),
        Some("disabled")
    );
    config.after = "bad".into();
    let invalid = admit_with(&config, &host).unwrap();
    assert!(!invalid.available);
    assert!(
        invalid
            .reason
            .as_deref()
            .unwrap()
            .contains("agents.hibernate")
    );
    invalid.publish(runtime).unwrap();
    assert_eq!(Admission::read(runtime).reason, invalid.reason);
    let report = inspect_with(&config, &host);
    assert!(matches!(report.checks[0].status, CheckStatus::Error));
}

#[test]
fn scope_argv_preserves_inner_command_and_names_workspace() {
    let workspace = WorkspaceId::from_project_root(Path::new("/project"));
    let argv = vec!["/bin/bwrap".into(), "--".into(), "provider".into()];
    let wrapped = scope_argv(&workspace, "claude", &argv);
    assert_eq!(wrapped.len(), 12 + argv.len());
    assert_eq!(
        &wrapped[..8],
        [
            "systemd-run",
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "-p",
            "MemoryAccounting=yes",
            "--unit"
        ]
    );
    assert!(wrapped[8].starts_with(&scope_prefix(&workspace)));
    assert!(wrapped[8].ends_with(".scope"));
    assert!(
        wrapped[8]
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    );
    assert_eq!(
        &wrapped[9..12],
        ["--description", "RimZ agent claude", "--"]
    );
    assert_eq!(&wrapped[12..], argv);
    assert_ne!(wrapped[8], scope_argv(&workspace, "claude", &argv)[8]);
}

#[test]
fn project_hibernation_projects_unloaded_at_only_when_unloaded() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
    let frozen_at = jiff::Timestamp::from_second(1_000).unwrap();
    let unloaded_at = jiff::Timestamp::from_second(2_000).unwrap();
    let make_agent = |sess: &str| {
        AgentState::seed(
            AgentKind::new_unchecked("claude"),
            sess.into(),
            crate::agents::AgentStatus::Idle,
            frozen_at,
        )
    };
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        id,
        vec![
            make_agent("swap"),
            make_agent("unloading"),
            make_agent("unloaded"),
        ],
        unloaded_at,
    );
    for (sess, stage, u_at) in [
        ("swap", crate::store::hibernate::Stage::Swap, None),
        ("unloading", crate::store::hibernate::Stage::Unloading, None),
        (
            "unloaded",
            crate::store::hibernate::Stage::Unloaded,
            Some(unloaded_at),
        ),
    ] {
        crate::store::hibernate::record(
            &paths,
            crate::store::hibernate::Entry {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: sess.into(),
                pane_id: format!("tmux:%{sess}").parse().unwrap(),
                scope: PathBuf::new(),
                provider_pid: 0,
                frozen_at,
                reclaimed_bytes: 4096,
                anon_at_freeze: 0,
                step: 0,
                wake_error: None,
                stage,
                unloaded_at: u_at,
                wrapper_pid: Some(std::process::id()),
                wrapper_start: None,
            },
        )
        .unwrap();
    }
    project_hibernation(&mut snapshot, &paths, &runtime);
    let by_id = |sess: &str| {
        snapshot
            .agents
            .iter()
            .find(|a| a.agent_id.as_str() == sess)
            .unwrap()
            .hibernation
            .as_ref()
            .unwrap()
    };
    assert_eq!(by_id("swap").unloaded_at, None);
    assert_eq!(by_id("unloading").unloaded_at, None);
    assert_eq!(by_id("unloaded").unloaded_at, Some(unloaded_at));
    assert_eq!(by_id("unloaded").frozen_at, frozen_at);
    assert_eq!(by_id("unloaded").reclaimed_bytes, 4096);
    let agent_by_id = |sess: &str| {
        snapshot
            .agents
            .iter()
            .find(|a| a.agent_id.as_str() == sess)
            .unwrap()
    };
    assert!(!agent_by_id("swap").is_unloaded());
    assert!(agent_by_id("unloading").is_unloaded());
    assert!(agent_by_id("unloaded").is_unloaded());
}

#[cfg(unix)]
#[test]
fn unload_eligibility_enforces_every_choice_8_hold_and_resumability_refusal() {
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
    let _sock = UnixDatagram::bind(&sock_path).unwrap();

    let mut base = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        "native-session-1".into(),
        crate::agents::AgentStatus::Idle,
        jiff::Timestamp::from_second(1_000).unwrap(),
    );
    base.turn_ended_at = Some(base.last_activity);
    base.worktree_path = Some(project.display().to_string());
    base.transcript_path = Some(transcript.display().to_string());

    let check = |agent: &AgentState, cfg: &MachineConfig, focused: bool, pane: &PaneId| {
        let target = HibernateTarget {
            agent,
            pane_id: pane,
            root_pid: std::process::id(),
            focused,
            project_root: &project,
            label: "@agent",
            replay_refusal: None,
        };
        let outcome = hibernate_agent(&store, &target, cfg, RequestedStage::Unload, false, || {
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
            HibernateOutcome::Entered(stage) => panic!("expected refusal, got {stage:?}"),
        }
    };

    // Disabled config refuses even --unload.
    let mut disabled = config.clone();
    disabled.agents.hibernate.enabled = Some(false);
    assert_eq!(check(&base, &disabled, false, &pane), Hold::Disabled);

    // Busy agent refuses.
    let mut busy = base.clone();
    busy.status = crate::agents::AgentStatus::Running;
    assert_eq!(check(&busy, &config, false, &pane), Hold::Busy);

    // Focused pane refuses even on manual hibernate.
    assert_eq!(check(&base, &config, true, &pane), Hold::Focused);

    // A budget park refuses although the store's row never projects it.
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
    assert_eq!(check(&base, &config, false, &pane), Hold::BudgetPark);
    crate::harness::budget::remove_ledger(store.runtime_paths(), &base.kind, &base.agent_id)
        .unwrap();

    // Missing wrapper control socket refuses before changing anything.
    let no_sock_pane: PaneId = "tmux:%99".parse().unwrap();
    assert_eq!(check(&base, &config, false, &no_sock_pane), Hold::NoWrapper);

    // Provisional session ID refuses.
    let mut provisional = base.clone();
    provisional.agent_id = "launch_abc123".into();
    assert_eq!(
        check(&provisional, &config, false, &pane),
        Hold::ProvisionalSession
    );

    // Adapter without exact-ID resume (unknown kind or adapter-refused session id) refuses.
    let mut unresumable = base.clone();
    unresumable.kind = AgentKind::new_unchecked("antigravity");
    unresumable.agent_id = "-dash-led".into();
    assert_eq!(
        check(&unresumable, &config, false, &pane),
        Hold::NotResumable
    );
    let mut unknown_kind = base.clone();
    unknown_kind.kind = AgentKind::new_unchecked("no-such-provider");
    assert_eq!(
        check(&unknown_kind, &config, false, &pane),
        Hold::NotResumable
    );

    // Unprompted session with no completed turn refuses.
    let mut no_turn = base.clone();
    no_turn.turn_ended_at = None;
    assert_eq!(
        check(&no_turn, &config, false, &pane),
        Hold::NoCompletedTurn
    );

    // Provider subagent and parented launched-child rows both refuse.
    let mut subagent = base.clone();
    subagent.parent_agent_id = Some("parent-sess".into());
    assert_eq!(
        check(&subagent, &config, false, &pane),
        Hold::ProviderSubagent
    );
    let mut child = base.clone();
    child.parent_agent_id = Some("parent-sess".into());
    child.launch_depth = Some(1);
    assert_eq!(check(&child, &config, false, &pane), Hold::LaunchedChild);

    // Session persistence disabled flags declared on Pi, OMP, and Muse adapters are checked
    // against the live provider process argv; unreadable live argv fails closed at preflight.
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
            check(&eph, &config, false, &pane),
            Hold::ResumePreflight { .. }
        ));
    }
    assert_eq!(
        execute::session_persistence_hold_from_argv("claude", None),
        None
    );

    // Saved cwd gone refuses at resume preflight.
    let mut missing_cwd = base.clone();
    missing_cwd.worktree_path = Some(dir.path().join("gone").display().to_string());
    assert!(matches!(
        check(&missing_cwd, &config, false, &pane),
        Hold::ResumePreflight { .. }
    ));

    // Missing transcript refuses at resume preflight.
    let mut missing_session = base.clone();
    missing_session.transcript_path = Some(dir.path().join("missing.jsonl").display().to_string());
    assert!(matches!(
        check(&missing_session, &config, false, &pane),
        Hold::ResumePreflight { .. }
    ));

    // Pending message holds with Hold::Message.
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
    assert_eq!(check(&base, &config, false, &pane), Hold::Message);

    use crate::store::run::RunStatus;
    let run = TestRun::new(&id, &base.kind, &project, RunStatus::Completed)
        .agent_id(base.agent_id.clone())
        .keep()
        .build();
    crate::harness::run::create(store.paths(), &run).unwrap();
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
    assert_eq!(check(&other, &config, false, &pane), Hold::SupervisedRun);

    type UnloadRunBuilder =
        fn(&mut AgentState, &Path, &WorkspaceId) -> Vec<crate::store::run::RunRecord>;
    let cleared = Hold::ResumePreflight {
        reason: "passed run holds".to_owned(),
    };
    let run_cases: [(&str, UnloadRunBuilder, Hold); 11] = [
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
        let outcome = hibernate_agent(
            &case_store,
            &target,
            &config,
            RequestedStage::Unload,
            false,
            || Ok(Some((agent.clone(), false))),
        )
        .unwrap();
        let got = match outcome {
            HibernateOutcome::Refused(hold) => hold,
            HibernateOutcome::Entered(stage) => panic!("{name}: expected refusal, got {stage:?}"),
        };
        actual_runs.push((name, got));
        expected_runs.push((name, want));
    }
    assert_eq!(actual_runs, expected_runs);
}

#[test]
fn admission_separates_swap_capability_from_unload_availability_across_host_classes() {
    // Linux with swap: both swap and unload active by default.
    let linux_swap = FakeHost::new();
    let defaults = HibernateConfig::default();
    let admitted = admit_with(&defaults, &linux_swap).unwrap();
    assert!(admitted.available);
    assert_eq!(admitted.reason, None);
    assert!(admitted.unload_available);
    assert_eq!(admitted.unload_reason, None);

    // unload_after = "off" disables automatic unload without disabling swap.
    let unload_off = HibernateConfig {
        unload_after: "off".into(),
        ..Default::default()
    };
    let admitted = admit_with(&unload_off, &linux_swap).unwrap();
    assert!(admitted.available);
    assert!(!admitted.unload_available);
    assert_eq!(admitted.unload_reason.as_deref(), Some("off"));

    // Invalid unload_after skips unloading with a doctor error check without disabling swap.
    let bad_unload = HibernateConfig {
        unload_after: "31d".into(),
        ..Default::default()
    };
    let admitted = admit_with(&bad_unload, &linux_swap).unwrap();
    assert!(admitted.available);
    assert!(!admitted.unload_available);
    assert!(
        admitted
            .unload_reason
            .as_deref()
            .unwrap()
            .contains("agents.hibernate.unload_after")
    );
    let report = inspect_with(&bad_unload, &linux_swap);
    assert_eq!(report.skipped, None);
    assert!(!report.unload_active);
    assert!(report.checks.iter().any(|check| {
        check.name == "unload_after" && matches!(check.status, CheckStatus::Error)
    }));

    // enabled = false switches off both swap and unloading on every host.
    let disabled = HibernateConfig {
        enabled: Some(false),
        ..Default::default()
    };
    let admitted = admit_with(&disabled, &linux_swap).unwrap();
    assert!(!admitted.available);
    assert!(!admitted.unload_available);
    assert_eq!(admitted.reason.as_deref(), Some("disabled"));
    assert_eq!(admitted.unload_reason.as_deref(), Some("disabled"));

    // Swapless Linux: swap unavailable, unload available.
    let mut swapless = FakeHost::new();
    swapless.missing = Some("swap");
    let admitted = admit_with(&defaults, &swapless).unwrap();
    assert!(!admitted.available);
    assert!(admitted.unload_available);
    assert_eq!(admitted.unload_reason, None);
    let admitted = admit_with(&unload_off, &swapless).unwrap();
    assert!(!admitted.available);
    assert!(!admitted.unload_available);

    // Off Linux: swap unavailable without Linux probes, unload available.
    let mut off_linux = FakeHost::new();
    off_linux.linux = false;
    let report = inspect_with(&defaults, &off_linux);
    assert!(report.checks.is_empty());
    assert_eq!(
        report.skipped.as_deref(),
        Some("Linux cgroup freezing is unavailable")
    );
    assert!(report.unload_active);
    assert_eq!(report.unload_skipped, None);
    let admitted = admit_with(&defaults, &off_linux).unwrap();
    assert!(!admitted.available);
    assert!(admitted.unload_available);
    let admitted = admit_with(&unload_off, &off_linux).unwrap();
    assert!(!admitted.available);
    assert!(!admitted.unload_available);
    let admitted = admit_with(&disabled, &off_linux).unwrap();
    assert!(!admitted.available);
    assert!(!admitted.unload_available);
}

#[test]
fn producer_selects_deepest_due_stage_across_all_three_host_classes() {
    let (_dir, store, agent, _policy, _scope) = decision_fixture();
    let paths = store.paths();
    let runtime = store.runtime_paths();
    let pane: PaneId = "tmux:%3".parse().unwrap();
    let mut config = MachineConfig::default();
    config.agents.hibernate.after = "30m".into();
    config.agents.hibernate.deep_after = "120m".into();
    config.agents.hibernate.unload_after = "6h".into();
    let policy = Policy::new(&config, &SeatPolicy::default()).unwrap();

    let t = |secs: i64| jiff::Timestamp::from_second(1_000 + secs).unwrap();
    let swap_entry = |step: u32| crate::store::hibernate::Entry {
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        pane_id: pane.clone(),
        scope: PathBuf::from("/sys/fs/cgroup/rimz-test.scope"),
        provider_pid: 42,
        frozen_at: t(1_800),
        anon_at_freeze: 600,
        step,
        wake_error: None,
        reclaimed_bytes: 300,
        stage: crate::store::hibernate::Stage::Swap,
        unloaded_at: None,
        wrapper_pid: None,
        wrapper_start: None,
    };

    let identity = StructuralIdentity::from_agent(&agent, &pane, 42, Some("b1"));
    let linux_swap = Admission {
        available: true,
        reason: None,
        unload_available: true,
        unload_reason: None,
    };
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &linux_swap,
            &RuntimeReads::new(runtime),
            &identity,
            t(1_799)
        ),
        None
    );
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &linux_swap,
            &RuntimeReads::new(runtime),
            &identity,
            t(1_800)
        ),
        Some(ProducerAction::Swap(SwapAction::Freeze))
    );
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            Some(&swap_entry(0)),
            &pane,
            false,
            &policy,
            &linux_swap,
            &RuntimeReads::new(runtime),
            &identity,
            t(3_600),
        ),
        Some(ProducerAction::Swap(SwapAction::Deepen { step: 1 }))
    );
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            Some(&swap_entry(3)),
            &pane,
            false,
            &policy,
            &linux_swap,
            &RuntimeReads::new(runtime),
            &identity,
            t(21_599),
        ),
        None
    );
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            Some(&swap_entry(3)),
            &pane,
            false,
            &policy,
            &linux_swap,
            &RuntimeReads::new(runtime),
            &identity,
            t(21_600),
        ),
        Some(ProducerAction::Unload)
    );
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &linux_swap,
            &RuntimeReads::new(runtime),
            &identity,
            t(21_600)
        ),
        Some(ProducerAction::Unload)
    );

    let mut unload_first = config.clone();
    unload_first.agents.hibernate.unload_after = "10m".into();
    let unload_first_policy = Policy::new(&unload_first, &SeatPolicy::default()).unwrap();
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            None,
            &pane,
            false,
            &unload_first_policy,
            &linux_swap,
            &RuntimeReads::new(runtime),
            &identity,
            t(600),
        ),
        Some(ProducerAction::Unload)
    );

    let mut off_cfg = config.clone();
    off_cfg.agents.hibernate.unload_after = "off".into();
    let off_policy = Policy::new(&off_cfg, &SeatPolicy::default()).unwrap();
    let swap_only = Admission {
        available: true,
        reason: None,
        unload_available: false,
        unload_reason: Some("off".into()),
    };
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            None,
            &pane,
            false,
            &off_policy,
            &swap_only,
            &RuntimeReads::new(runtime),
            &identity,
            t(21_600)
        ),
        Some(ProducerAction::Swap(SwapAction::Freeze))
    );
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            Some(&swap_entry(3)),
            &pane,
            false,
            &off_policy,
            &swap_only,
            &RuntimeReads::new(runtime),
            &identity,
            t(21_600),
        ),
        None
    );

    for reason in ["swap is absent", "Linux cgroup freezing is unavailable"] {
        let unload_only = Admission {
            available: false,
            reason: Some(reason.into()),
            unload_available: true,
            unload_reason: None,
        };
        assert_eq!(
            plan_agent_action(
                &agent,
                &[],
                None,
                &pane,
                false,
                &policy,
                &unload_only,
                &RuntimeReads::new(runtime),
                &identity,
                t(1_800)
            ),
            None,
            "{reason}: must not freeze at after"
        );
        assert_eq!(
            plan_agent_action(
                &agent,
                &[],
                None,
                &pane,
                false,
                &policy,
                &unload_only,
                &RuntimeReads::new(runtime),
                &identity,
                t(21_599)
            ),
            None,
            "{reason}: must wait for unload_after"
        );
        assert_eq!(
            plan_agent_action(
                &agent,
                &[],
                None,
                &pane,
                false,
                &policy,
                &unload_only,
                &RuntimeReads::new(runtime),
                &identity,
                t(21_600)
            ),
            Some(ProducerAction::Unload),
            "{reason}: must unload at unload_after"
        );
    }

    let mut unloaded_entry = swap_entry(0);
    unloaded_entry.stage = crate::store::hibernate::Stage::Unloaded;
    unloaded_entry.unloaded_at = Some(t(21_600));
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            Some(&unloaded_entry),
            &pane,
            false,
            &policy,
            &linux_swap,
            &RuntimeReads::new(runtime),
            &identity,
            t(25_000),
        ),
        None
    );
    record_unload_wake_pending(
        runtime,
        &pane,
        &agent.kind,
        &agent.agent_id,
        Some(std::process::id()),
        crate::proc::process_start_token(std::process::id()),
    );
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &linux_swap,
            &RuntimeReads::new(runtime),
            &identity,
            jiff::Timestamp::now(),
        ),
        None,
        "resuming pane must not be treated as resting and due again"
    );
    clear_unload_wake_pending(runtime, &pane);

    // End-to-end producer loop spawns and paces on swapless/off-Linux admission, and respects
    // enabled = false.
    let unload_only = Admission {
        available: false,
        reason: Some("Linux cgroup freezing is unavailable".into()),
        unload_available: true,
        unload_reason: None,
    };
    unload_only.publish(runtime).unwrap();
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        paths.workspace_id.clone(),
        vec![agent.clone()],
        t(21_600),
    );
    std::sync::Arc::make_mut(&mut snapshot.agent_panes).push(crate::store::snapshot::PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: agent.kind.clone(),
        kind_ordinal: None,
        name: None,
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: Some(agent.agent_id.clone()),
        pane_id: pane.clone(),
        pane_pid: Some(42),
        worktree_path: None,
        worktree_branch: None,
    });
    let spawned = |snap: &crate::store::snapshot::SidebarSnapshot, cfg: &MachineConfig| {
        let mut batches = Vec::new();
        hibernate_idle_agents_with(
            snap,
            paths,
            runtime,
            cfg,
            &SeatPolicy::default(),
            Some("build-1"),
            |path| {
                batches.push(HibernateBatchRequest::take_file(path).unwrap());
                true
            },
            |_| {},
        );
        batches
    };
    let mut disabled = config.clone();
    disabled.agents.hibernate.enabled = Some(false);
    assert!(spawned(&snapshot, &disabled).is_empty());
    let batches = spawned(&snapshot, &config);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].requests[0].stage, BatchStage::Unload);
    let _batch_lock =
        crate::disk::lock::WorkspaceLock::try_acquire(&paths.lock_path(BATCH_LOCK_NAME))
            .unwrap()
            .expect("batch lock free");
    assert!(
        spawned(&snapshot, &config).is_empty(),
        "automatic unload skips spawning while a batch helper holds the lock"
    );
}

#[cfg(unix)]
#[test]
fn automatic_unload_via_run_batch_enforces_unload_after_and_appends_assist() {
    use crate::harness::assist_log::Assist;
    use crate::store::hibernate::{Entry, Stage};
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

    let admission = Admission {
        available: false,
        reason: Some("Linux cgroup freezing is unavailable".into()),
        unload_available: true,
        unload_reason: None,
    };
    admission.publish(&runtime).unwrap();

    let now = jiff::Timestamp::now();
    let rested_recent = now - std::time::Duration::from_secs(60);
    let rested_long = now - std::time::Duration::from_secs(7 * 3600);

    let make_agent = |rested: jiff::Timestamp| {
        let mut agent = AgentState::seed(
            AgentKind::new_unchecked("claude"),
            "native-auto-unload".into(),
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
        std::sync::Arc::make_mut(&mut snap.agent_panes).push(crate::store::snapshot::PaneAgent {
            checkout: None,
            root_lane: false,
            lane: None,
            kind: agent.kind.clone(),
            kind_ordinal: None,
            name: None,
            name_explicit: false,
            profile: None,
            role: None,
            channel: None,
            agent_id: Some(agent.agent_id.clone()),
            pane_id: pane.clone(),
            pane_pid: Some(std::process::id()),
            worktree_path: None,
            worktree_branch: None,
        });
        snap
    };

    let request = HibernateHelperRequest {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "native-auto-unload".into(),
        pane_id: pane.clone(),
        root_pid: std::process::id(),
        stage: BatchStage::Unload,
        planned_past: None,
    };
    let batch = single_batch(id.clone(), crate::build_id::current(), request.clone());

    let mut config = MachineConfig::default();
    config.agents.hibernate.after = "1m".into();
    config.agents.hibernate.deep_after = "2m".into();
    config.agents.hibernate.unload_after = "6h".into();

    let recent_agent = make_agent(rested_recent);
    let recent_snap = make_snapshot(&recent_agent);
    let mut assists = Vec::new();
    execute::run_batch_with(
        &store,
        Some(&project),
        &batch,
        &config,
        std::time::Duration::from_secs(60),
        |_, _| None,
        || Ok(recent_snap.clone()),
        |record| assists.push(record),
        ScopeView::probe,
        crate::proc::cgroup::reclaim,
    )
    .unwrap();
    assert!(assists.is_empty());
    assert!(crate::store::hibernate::read(&paths).is_empty());
    assert!(matches!(
        read_verdicts(&runtime)
            .get(&request.kind, &request.agent_id)
            .and_then(|record| record.unload.as_ref()),
        Some(StageVerdict {
            class: VerdictClass::Transient { .. },
            ..
        })
    ));
    let _ = std::fs::remove_file(verdicts_path(&runtime));

    let mut off_cfg = config.clone();
    off_cfg.agents.hibernate.unload_after = "off".into();
    let due_agent = make_agent(rested_long);
    let due_snap = make_snapshot(&due_agent);
    execute::run_batch_with(
        &store,
        Some(&project),
        &batch,
        &off_cfg,
        std::time::Duration::from_secs(60),
        |_, _| None,
        || Ok(due_snap.clone()),
        |record| assists.push(record),
        ScopeView::probe,
        crate::proc::cgroup::reclaim,
    )
    .unwrap();
    assert!(assists.is_empty());
    assert!(crate::store::hibernate::read(&paths).is_empty());
    let _ = std::fs::remove_file(verdicts_path(&runtime));

    crate::store::hibernate::record(
        &paths,
        Entry {
            kind: due_agent.kind.clone(),
            agent_id: due_agent.agent_id.clone(),
            pane_id: pane.clone(),
            scope: PathBuf::from("/sys/fs/cgroup/rimz-test.scope"),
            provider_pid: std::process::id(),
            frozen_at: rested_long,
            anon_at_freeze: 8192,
            step: 3,
            wake_error: None,
            reclaimed_bytes: 4096,
            stage: Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();

    let responder_paths = paths.clone();
    let responder = std::thread::spawn(move || {
        let mut buf = [0u8; 4];
        let (len, _) = sock.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..len], b"u");
        let mut entry = crate::store::hibernate::read(&responder_paths)
            .into_iter()
            .next()
            .expect("unloading entry present");
        assert_eq!(entry.stage(), Stage::Unloading);
        entry.stage = Stage::Unloaded;
        entry.unloaded_at = Some(jiff::Timestamp::now());
        entry.reclaimed_bytes = entry.reclaimed_bytes.saturating_add(8192);
        entry.wrapper_pid = Some(std::process::id());
        crate::store::hibernate::record(&responder_paths, entry).unwrap();
    });

    execute::run_batch_with(
        &store,
        Some(&project),
        &batch,
        &config,
        std::time::Duration::from_secs(60),
        |_, _| None,
        || Ok(due_snap.clone()),
        |record| assists.push(record),
        ScopeView::probe,
        crate::proc::cgroup::reclaim,
    )
    .unwrap();
    responder.join().unwrap();

    let entries = crate::store::hibernate::read(&paths);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].stage(), Stage::Unloaded);
    assert_eq!(entries[0].reclaimed_bytes, 4096 + 8192);

    assert_eq!(assists.len(), 1, "{assists:?}");
    match &assists[0].assist {
        Assist::Hibernate {
            frozen,
            unloaded,
            reclaimed_bytes,
            hold,
            error,
            ..
        } => {
            assert!(!frozen);
            assert!(*unloaded);
            assert_eq!(*reclaimed_bytes, Some(8192));
            assert_eq!(*hold, None);
            assert_eq!(*error, None);
        }
        other => panic!("expected Assist::Hibernate, got {other:?}"),
    }
}

/// An automatic unload refused on a check only the helper makes falls through to the swap stage
/// the agent qualifies for, and the planner offers that stage instead of the unload until the
/// agent rests again.
#[cfg(unix)]
#[test]
fn refused_automatic_unload_falls_through_to_swap_until_the_next_rest() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let id = WorkspaceId::from_project_root(&project);
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths, runtime.clone()).unwrap();
    // No wrapper control socket is bound for the pane, so the unload refuses with NoWrapper.
    let pane: PaneId = "tmux:%8".parse().unwrap();
    let admission = Admission {
        available: true,
        reason: None,
        unload_available: true,
        unload_reason: None,
    };
    admission.publish(&runtime).unwrap();

    let now = jiff::Timestamp::now();
    let rested = now - std::time::Duration::from_secs(7 * 3600);
    let mut agent = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        "native-refused-unload".into(),
        crate::agents::AgentStatus::Idle,
        rested,
    );
    agent.turn_ended_at = Some(rested);
    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        id.clone(),
        vec![agent.clone()],
        now,
    );
    snapshot.project_root = Some(project.clone());
    std::sync::Arc::make_mut(&mut snapshot.agent_panes).push(crate::store::snapshot::PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: agent.kind.clone(),
        kind_ordinal: None,
        name: None,
        name_explicit: false,
        profile: None,
        role: None,
        channel: None,
        agent_id: Some(agent.agent_id.clone()),
        pane_id: pane.clone(),
        pane_pid: Some(std::process::id()),
        worktree_path: None,
        worktree_branch: None,
    });
    let batch = single_batch(
        id.clone(),
        crate::build_id::current(),
        HibernateHelperRequest {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: pane.clone(),
            root_pid: std::process::id(),
            stage: BatchStage::Unload,
            planned_past: None,
        },
    );
    let mut config = MachineConfig::default();
    config.agents.hibernate.after = "1m".into();
    config.agents.hibernate.deep_after = "2m".into();
    config.agents.hibernate.unload_after = "6h".into();

    let mut assists = Vec::new();
    execute::run_batch_with(
        &store,
        Some(&project),
        &batch,
        &config,
        std::time::Duration::from_secs(60),
        |_, _| None,
        || Ok(snapshot.clone()),
        |record| assists.push(record),
        ScopeView::probe,
        crate::proc::cgroup::reclaim,
    )
    .unwrap();
    let holds: Vec<_> = assists
        .iter()
        .map(|record| match &record.assist {
            crate::harness::assist_log::Assist::Hibernate { hold, .. } => hold.clone(),
            other => panic!("expected Assist::Hibernate, got {other:?}"),
        })
        .collect();
    assert_eq!(
        holds.first(),
        Some(&Some(Hold::NoWrapper.reason())),
        "the refused unload is reported: {holds:?}"
    );
    assert_eq!(
        holds.len(),
        2,
        "the refusal falls through to a swap freeze, whose own hold is reported: {holds:?}"
    );

    let policy = Policy::lenient(&config, &SeatPolicy::default());
    let pid = std::process::id();
    let build = crate::build_id::current();
    let plan = |agent: &AgentState, pane_pid: u32, at: jiff::Timestamp| {
        let identity = StructuralIdentity::from_agent(agent, &pane, pane_pid, build);
        plan_agent_action(
            agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &admission,
            &RuntimeReads::new(&runtime),
            &identity,
            at,
        )
    };
    let verdict = read_verdicts(&runtime)
        .get(&agent.kind, &agent.agent_id)
        .cloned()
        .unwrap_or_default();
    assert!(matches!(
        verdict.unload,
        Some(StageVerdict {
            class: VerdictClass::Structural { .. },
            ..
        })
    ));
    assert!(matches!(
        verdict.swap,
        Some(StageVerdict {
            class: VerdictClass::Structural { .. },
            ..
        })
    ));
    assert_eq!(
        plan(&agent, pid, now),
        None,
        "both unload (NoWrapper) and swap (NoScope) are structurally suppressed"
    );
    let mut rested_again = agent.clone();
    rested_again.last_activity = now + std::time::Duration::from_secs(1);
    rested_again.turn_ended_at = Some(rested_again.last_activity);
    assert_eq!(
        plan(
            &rested_again,
            pid,
            now + std::time::Duration::from_secs(7 * 3600)
        ),
        None,
        "structural NoWrapper and NoScope stay suppressed on a new rest until identity changes"
    );
    assert_eq!(
        plan(
            &rested_again,
            pid + 1,
            now + std::time::Duration::from_secs(7 * 3600)
        ),
        Some(ProducerAction::Unload),
        "an identity change voids the structural NoWrapper verdict"
    );
    execute::clear_verdict_slot(&runtime, &agent.kind, &agent.agent_id, StageSlot::Swap);
    assert_eq!(
        plan(&agent, pid, now),
        Some(ProducerAction::Swap(SwapAction::Freeze)),
        "when swap is not refused, structural NoWrapper falls through to swap"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn open_session_run_refuses_automatic_unload_as_supervised_run_and_freezes_in_same_request() {
    use crate::harness::assist_log::Assist;
    use crate::proc::cgroup::ReclaimReport;
    use crate::store::hibernate::Stage;
    use crate::store::run::{ReportTo, RunLifecycle, RunRecord, RunStatus};
    use crate::store::workflow_run::Pin;
    use std::os::unix::net::UnixDatagram;

    let run_case = |lifecycle: RunLifecycle| {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let id = WorkspaceId::from_project_root(&project);
        let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
        let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
        let store = Store::open(paths.clone(), runtime.clone()).unwrap();
        let pane: PaneId = "tmux:%12".parse().unwrap();
        let transcript = dir.path().join("session.jsonl");
        std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();

        let sock_path = runtime.wrapper_control_socket_path(&pane);
        std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
        let _sock = UnixDatagram::bind(&sock_path).unwrap();

        let uid = nix::unistd::Uid::current().as_raw();
        let scope = ScopePath::from_cgroup(
            dir.path(),
            &format!(
                "0::/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{}step.scope",
                scope_prefix(&id)
            ),
        )
        .unwrap();
        std::fs::create_dir_all(scope.as_path()).unwrap();
        std::fs::write(scope.as_path().join("cgroup.freeze"), "0").unwrap();
        std::fs::write(scope.as_path().join("cgroup.events"), "frozen 1\n").unwrap();
        std::fs::write(
            scope.as_path().join("memory.stat"),
            "anon 600\nfile 20\nworkingset_refault_anon 0\nworkingset_refault_file 0\n",
        )
        .unwrap();

        let admission = Admission {
            available: true,
            reason: None,
            unload_available: true,
            unload_reason: None,
        };
        admission.publish(&runtime).unwrap();

        let now = jiff::Timestamp::now();
        let rested = now - std::time::Duration::from_secs(7 * 3600);
        let mut agent = AgentState::seed(
            AgentKind::new_unchecked("claude"),
            "native-session-step".into(),
            crate::agents::AgentStatus::Idle,
            rested,
        );
        agent.name = Some("step".into());
        agent.launch_id = Some("launch_step".into());
        agent.turn_ended_at = Some(rested);
        agent.worktree_path = Some(project.display().to_string());
        agent.transcript_path = Some(transcript.display().to_string());

        let mut run = RunRecord::new(
            id.clone(),
            agent.kind.clone(),
            crate::agents::PermissionMode::Auto,
            "work".into(),
            project.clone(),
        );
        run.lifecycle = lifecycle;
        run.report_to = ReportTo::Nobody;
        run.agent_name = Some("step".into());
        run.launch_id = Some("launch_step".into());
        run.workflow_step = Some(Pin {
            run: crate::ids::WorkflowRunId::new(),
            step: 1,
            attempt: 1,
        });
        run.status = RunStatus::Running;
        crate::harness::run::create(&paths, &run).unwrap();

        let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
            id.clone(),
            vec![agent.clone()],
            now,
        );
        snapshot.project_root = Some(project.clone());
        std::sync::Arc::make_mut(&mut snapshot.agent_panes).push(
            crate::store::snapshot::PaneAgent {
                checkout: None,
                root_lane: false,
                lane: None,
                kind: agent.kind.clone(),
                kind_ordinal: None,
                name: agent.name.clone(),
                name_explicit: false,
                profile: None,
                role: None,
                channel: None,
                agent_id: Some(agent.agent_id.clone()),
                pane_id: pane.clone(),
                pane_pid: Some(std::process::id()),
                worktree_path: None,
                worktree_branch: None,
            },
        );
        let batch = single_batch(
            id,
            crate::build_id::current(),
            HibernateHelperRequest {
                kind: agent.kind.clone(),
                agent_id: agent.agent_id.clone(),
                pane_id: pane.clone(),
                root_pid: std::process::id(),
                stage: BatchStage::Unload,
                planned_past: None,
            },
        );
        let mut config = MachineConfig::default();
        config.agents.hibernate.after = "1m".into();
        config.agents.hibernate.deep_after = "2m".into();
        config.agents.hibernate.unload_after = "6h".into();

        let probe_scope = scope.clone();
        let mut assists = Vec::new();
        execute::run_batch_with(
            &store,
            Some(&project),
            &batch,
            &config,
            std::time::Duration::from_secs(60),
            |_, _| None,
            || Ok(snapshot.clone()),
            |record| assists.push(record),
            |_, _, _, focused| ScopeView {
                scope: Some(probe_scope.clone()),
                provider_pid: 42,
                members: vec![42],
                parents: [(42, ("claude".into(), 1))].into(),
                focused,
            },
            |_, _| {
                Ok(ReclaimReport {
                    before: 400,
                    after: 100,
                })
            },
        )
        .unwrap();

        let frozen_flag = std::fs::read_to_string(scope.as_path().join("cgroup.freeze")).unwrap();
        let entries = crate::store::hibernate::read(&paths);
        let verdict = read_verdicts(&runtime)
            .get(&agent.kind, &agent.agent_id)
            .cloned()
            .unwrap_or_default();
        let policy = Policy::lenient(&config, &SeatPolicy::default());
        let identity = StructuralIdentity::from_agent(
            &agent,
            &pane,
            std::process::id(),
            crate::build_id::current(),
        );
        let next_plan = plan_agent_action(
            &agent,
            &[],
            entries.first(),
            &pane,
            false,
            &policy,
            &admission,
            &RuntimeReads::new(&runtime),
            &identity,
            now + std::time::Duration::from_secs(60 * 60),
        );
        (assists, frozen_flag, entries, verdict, next_plan)
    };

    let (assists, frozen_flag, entries, verdict, next_plan) = run_case(RunLifecycle::Session);
    assert_eq!(
        assists.len(),
        2,
        "expected SupervisedRun hold then freeze: {assists:?}"
    );
    assert!(
        matches!(
            &assists[0].assist,
            Assist::Hibernate {
                frozen: false,
                unloaded: false,
                reclaimed_bytes: None,
                hold: Some(reason),
                error: None,
                ..
            } if reason == &Hold::SupervisedRun.reason()
        ),
        "first assist must record SupervisedRun: {assists:?}"
    );
    assert!(
        matches!(
            &assists[1].assist,
            Assist::Hibernate {
                frozen: true,
                unloaded: false,
                reclaimed_bytes: Some(300),
                hold: None,
                error: None,
                ..
            }
        ),
        "second assist must record the swap freeze: {assists:?}"
    );
    assert!(
        matches!(
            verdict.unload,
            Some(StageVerdict {
                class: VerdictClass::RestScoped,
                ..
            })
        ),
        "unload SupervisedRun must be recorded as RestScoped: {verdict:?}"
    );
    assert_eq!(verdict.swap, None);
    assert_eq!(frozen_flag, "1");
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].stage(), Stage::Swap);
    assert_eq!(entries[0].step, 0);
    assert_eq!(entries[0].reclaimed_bytes, 300);
    assert_eq!(entries[0].anon_at_freeze, 600);
    assert_eq!(
        next_plan,
        Some(ProducerAction::Swap(SwapAction::Deepen { step: 1 })),
        "after SupervisedRun refusal and freeze, the next due pass deepens instead of retrying unload"
    );

    let (turn_assists, turn_frozen_flag, turn_entries, turn_verdict, _) =
        run_case(RunLifecycle::Turn);
    assert!(
        turn_assists.is_empty(),
        "open Turn run refuses as OpenRun without an assist: {turn_assists:?}"
    );
    assert!(
        matches!(
            turn_verdict.unload,
            Some(StageVerdict {
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            })
        ),
        "open Turn run must record a transient verdict in unload slot: {turn_verdict:?}"
    );
    assert!(
        matches!(
            turn_verdict.swap,
            Some(StageVerdict {
                ref reason,
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if reason == "OpenRun"
        ),
        "open Turn run must also settle transient OpenRun in swap slot: {turn_verdict:?}"
    );
    assert_eq!(turn_frozen_flag, "0");
    assert!(turn_entries.is_empty(), "{turn_entries:?}");
}

#[cfg(unix)]
#[test]
fn automatic_unload_honors_trusted_room_keep_warm_for_linked_worktree_and_refuses_without_root() {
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

    Admission {
        available: false,
        reason: Some("no swap".into()),
        unload_available: true,
        unload_reason: None,
    }
    .publish(&runtime)
    .unwrap();

    let now = jiff::Timestamp::now();
    // 3m idle: past unload_after (2m), yet within Claude's 5m prompt cache TTL so
    // keep-warm ("2h") actively holds while the cache can stay warm.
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
    std::sync::Arc::make_mut(&mut snap.agent_panes).push(crate::store::snapshot::PaneAgent {
        checkout: None,
        root_lane: false,
        lane: None,
        kind: agent.kind.clone(),
        kind_ordinal: None,
        name: None,
        name_explicit: false,
        profile: agent.profile.clone(),
        role: None,
        channel: None,
        agent_id: Some(agent.agent_id.clone()),
        pane_id: pane.clone(),
        pane_pid: Some(std::process::id()),
        worktree_path: Some(linked_worktree.display().to_string()),
        worktree_branch: None,
    });

    let batch = single_batch(
        id.clone(),
        crate::build_id::current(),
        HibernateHelperRequest {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: pane.clone(),
            root_pid: std::process::id(),
            stage: BatchStage::Unload,
            planned_past: None,
        },
    );

    let mut config =
        MachineConfig::parse_text(&home.join("config.toml"), "", &home).expect("parse machine cfg");
    config.agents.hibernate.after = "1m".into();
    config.agents.hibernate.deep_after = "2m".into();
    config.agents.hibernate.unload_after = "2m".into();

    // Sanity check: the trusted room project root holds the agent via keep-warm,
    // while the linked worktree path does not.
    let loaded_err = crate::config::effective::load(&config, &project).err();
    let room_seat = SeatPolicy::load(&config, Some(&project));
    assert!(
        room_seat
            .holding(&agent, &[], &config.harness, now)
            .is_some(),
        "trusted room project root must load keep-warm for @warm (err={loaded_err:?}, horizon={:?}, ttl={:?}, cold={:?})",
        room_seat.horizon(&agent, &[], &config.harness),
        config.harness.ping_lifetime(&agent),
        config.harness.cache_cold_at(&agent),
    );
    assert!(
        SeatPolicy::load(&config, Some(&linked_worktree))
            .holding(&agent, &[], &config.harness, now)
            .is_none(),
        "linked worktree must not carry the room's trusted keep-warm profile"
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
            entry.stage = Stage::Unloaded;
            entry.unloaded_at = Some(jiff::Timestamp::now());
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
        ScopeView::probe,
        crate::proc::cgroup::reclaim,
    )
    .unwrap();
    responder.join().unwrap();

    assert!(
        crate::store::hibernate::read(&paths).is_empty(),
        "trusted room project root's keep-warm policy must hold automatic unload for a linked-worktree agent"
    );
    assert!(assists.is_empty());

    std::fs::remove_file(&paths.workspace_record).unwrap();
    let mut no_warm_agent = agent.clone();
    no_warm_agent.profile = None;
    let mut no_warm_snap = snap.clone();
    std::sync::Arc::make_mut(&mut no_warm_snap.agents)[0] = no_warm_agent;

    let sock2 = UnixDatagram::bind(&sock_path).ok();
    if let Some(sock2) = sock2 {
        sock2
            .set_read_timeout(Some(std::time::Duration::from_millis(300)))
            .unwrap();
        let responder_paths = paths.clone();
        let responder2 = std::thread::spawn(move || {
            let mut buf = [0u8; 4];
            if let Ok((len, _)) = sock2.recv_from(&mut buf)
                && &buf[..len] == b"u"
                && let Some(mut entry) = crate::store::hibernate::read(&responder_paths)
                    .into_iter()
                    .next()
            {
                entry.stage = Stage::Unloaded;
                entry.unloaded_at = Some(jiff::Timestamp::now());
                entry.wrapper_pid = Some(std::process::id());
                let _ = crate::store::hibernate::record(&responder_paths, entry);
            }
        });
        execute::run_batch_with(
            &store,
            None,
            &batch,
            &config,
            std::time::Duration::from_secs(60),
            |_, _| None,
            || Ok(no_warm_snap.clone()),
            |record| assists.push(record),
            ScopeView::probe,
            crate::proc::cgroup::reclaim,
        )
        .unwrap();
        responder2.join().unwrap();
    } else {
        execute::run_batch_with(
            &store,
            None,
            &batch,
            &config,
            std::time::Duration::from_secs(60),
            |_, _| None,
            || Ok(no_warm_snap.clone()),
            |record| assists.push(record),
            ScopeView::probe,
            crate::proc::cgroup::reclaim,
        )
        .unwrap();
    }
    assert!(
        crate::store::hibernate::read(&paths).is_empty(),
        "run_batch_with must refuse when no room project root is available"
    );
}

#[cfg(unix)]
#[test]
fn unload_resume_preflight_uses_relaunch_login_remediation_text() {
    use std::os::unix::net::UnixDatagram;

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let id = WorkspaceId::from_project_root(&project);
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime.clone()).unwrap();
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
    let outcome = hibernate_agent(
        &store,
        &target,
        &config,
        RequestedStage::Unload,
        false,
        || Ok(Some((agent.clone(), false))),
    )
    .unwrap();
    match outcome {
        HibernateOutcome::Refused(Hold::ResumePreflight { reason }) => {
            assert!(
                reason.contains("rimz accounts add claude work"),
                "unload preflight must carry resume's remediation text, got: {reason}"
            );
        }
        other => panic!("expected ResumePreflight refusal, got {other:?}"),
    }
}

/// Unload refuses an agent its wake could not resume as itself: the profile it launched from
/// now names another provider, which the wake's restart posture refuses.
#[cfg(unix)]
#[test]
fn unload_resume_preflight_applies_the_restart_posture_refusal() {
    use std::os::unix::net::UnixDatagram;

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let id = WorkspaceId::from_project_root(&project);
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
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
    let outcome = hibernate_agent(
        &store,
        &target,
        &config,
        RequestedStage::Unload,
        false,
        || Ok(Some((agent.clone(), false))),
    )
    .unwrap();
    match outcome {
        HibernateOutcome::Refused(Hold::ResumePreflight { reason }) => {
            assert_eq!(
                reason, refusal,
                "unload preflight must carry restart's posture refusal"
            );
        }
        other => panic!("expected ResumePreflight refusal, got {other:?}"),
    }
}

#[test]
fn decide_holds_on_active_focus_anchor_without_focused_scope() {
    let (_dir, store, mut agent, policy, scope) = decision_fixture();
    let pane: PaneId = "tmux:%11".parse().unwrap();
    agent.pane = Some(crate::pane::PaneRef::from_id(pane.clone()));
    let anchor = crate::mux::focus_anchor::FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-test".into(),
        pane_id: pane,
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
        decision(&store, &agent, &policy, &scope, 2_000),
        Verdict::Hold(Hold::Focused),
        "decide must honor an active focus anchor even when ScopeView::focused is false"
    );
}

#[test]
fn decide_ignores_focus_anchor_from_another_session() {
    let (dir, store, mut agent, policy, scope) = decision_fixture();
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
    let pane: PaneId = "tmux:%11".parse().unwrap();
    agent.pane = Some(crate::pane::PaneRef::from_id(pane.clone()));
    let anchor = crate::mux::focus_anchor::FocusAnchor {
        nonce: crate::ids::FocusNonce::new(),
        session_name: "rimz-other".into(),
        pane_id: pane,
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
        decision(&store, &agent, &policy, &scope, 2_000),
        Verdict::Hibernate { idle_secs: 1_000 }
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
fn verdict_classes_suppress_and_clear_by_identity_backoff_and_rest() {
    let (_dir, store, mut agent, _policy, _scope) = decision_fixture();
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
    config.agents.hibernate.deep_after = "120m".into();
    config.agents.hibernate.unload_after = "6h".into();
    let policy = Policy::new(&config, &SeatPolicy::default()).unwrap();
    let both = Admission {
        available: true,
        reason: None,
        unload_available: true,
        unload_reason: None,
    };
    let t = |secs: i64| jiff::Timestamp::from_second(1_000 + secs).unwrap();
    let base_id = StructuralIdentity::from_agent(&agent, &pane, 42, Some("build-a"));

    execute::record_verdict_slot(
        runtime,
        &agent.kind,
        &agent.agent_id,
        StageSlot::Swap,
        "NoScope",
        execute::VerdictInput::Structural(base_id.clone()),
        t(1_800),
    );
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &both,
            &RuntimeReads::new(runtime),
            &base_id,
            t(1_800),
        ),
        None,
        "swap-structural NoScope must suppress freeze"
    );
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &both,
            &RuntimeReads::new(runtime),
            &base_id,
            t(21_600),
        ),
        Some(ProducerAction::Unload),
        "swap-structural NoScope must still unload at unload_after"
    );

    let mut new_rest = agent.clone();
    new_rest.last_activity = t(2_000);
    new_rest.turn_ended_at = Some(t(2_000));
    let new_rest_id = StructuralIdentity::from_agent(&new_rest, &pane, 42, Some("build-a"));
    assert_eq!(
        plan_agent_action(
            &new_rest,
            &[],
            None,
            &pane,
            false,
            &policy,
            &both,
            &RuntimeReads::new(runtime),
            &new_rest_id,
            t(3_800),
        ),
        None,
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
    let mut mutation_results = Vec::new();
    for (field, mutated) in &identity_mutations {
        let planned = plan_agent_action(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &both,
            &RuntimeReads::new(runtime),
            mutated,
            t(1_800),
        );
        mutation_results.push((*field, planned));
    }
    let expected_mutations: Vec<_> = identity_mutations
        .iter()
        .map(|(field, _)| (*field, Some(ProducerAction::Swap(SwapAction::Freeze))))
        .collect();
    assert_eq!(mutation_results, expected_mutations);

    execute::clear_verdict_slot(runtime, &agent.kind, &agent.agent_id, StageSlot::Swap);
    execute::record_verdict_slot(
        runtime,
        &agent.kind,
        &agent.agent_id,
        StageSlot::Unload,
        &Hold::SupervisedRun.reason(),
        execute::VerdictInput::RestScoped,
        t(21_600),
    );
    assert_eq!(
        plan_agent_action(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &both,
            &RuntimeReads::new(runtime),
            &base_id,
            t(21_600),
        ),
        Some(ProducerAction::Swap(SwapAction::Freeze)),
        "unload-rest-scoped suppresses unload and falls through to swap"
    );
    let mut rested_later = agent.clone();
    rested_later.last_activity = t(21_601);
    rested_later.turn_ended_at = Some(t(21_601));
    assert_eq!(
        plan_agent_action(
            &rested_later,
            &[],
            None,
            &pane,
            false,
            &policy,
            &both,
            &RuntimeReads::new(runtime),
            &base_id,
            t(43_201),
        ),
        Some(ProducerAction::Unload),
        "new rest clears rest-scoped unload verdict"
    );

    execute::clear_verdict_slot(runtime, &agent.kind, &agent.agent_id, StageSlot::Unload);
    let expected_delays = [60_i64, 120, 240, 480, 900, 900];
    let mut now = t(1_800);
    let mut observed = Vec::new();
    for (idx, &delay) in expected_delays.iter().enumerate() {
        execute::record_verdict_slot(
            runtime,
            &agent.kind,
            &agent.agent_id,
            StageSlot::Swap,
            "ForeignProcess",
            execute::VerdictInput::Transient {
                agent_rested_at: Some(rested_at(&agent)),
            },
            now,
        );
        let before = plan_agent_action(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &both,
            &RuntimeReads::new(runtime),
            &base_id,
            now + std::time::Duration::from_secs((delay - 1) as u64),
        );
        let at_due = plan_agent_action(
            &agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &both,
            &RuntimeReads::new(runtime),
            &base_id,
            now + std::time::Duration::from_secs(delay as u64),
        );
        observed.push((idx + 1, before.is_none(), at_due.is_some()));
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
    assert_eq!(
        plan_agent_action(
            &reset_agent,
            &[],
            None,
            &pane,
            false,
            &policy,
            &both,
            &RuntimeReads::new(runtime),
            &base_id,
            after_rest,
        ),
        Some(ProducerAction::Swap(SwapAction::Freeze)),
        "new rest voids transient verdict"
    );
    execute::record_verdict_slot(
        runtime,
        &reset_agent.kind,
        &reset_agent.agent_id,
        StageSlot::Swap,
        "ForeignProcess",
        execute::VerdictInput::Transient {
            agent_rested_at: Some(rested_at(&reset_agent)),
        },
        after_rest,
    );
    let record = read_verdicts(runtime)
        .get(&reset_agent.kind, &reset_agent.agent_id)
        .cloned()
        .unwrap_or_default();
    assert!(
        matches!(
            record.swap,
            Some(StageVerdict {
                class: VerdictClass::Transient { attempts: 1, retry_at },
                ..
            }) if retry_at == after_rest + std::time::Duration::from_secs(60)
        ),
        "new rest resets transient backoff attempts to 1 (60s): {record:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn helper_records_every_outcome_class_and_logs_only_allowed_holds() {
    use crate::proc::cgroup::{CgroupErr, ReclaimReport};

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let id = WorkspaceId::from_project_root(&project);
    let paths = crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap();
    let runtime = crate::RuntimePaths::under(id.clone(), &dir.path().join("rt")).unwrap();
    let store = Store::open(paths.clone(), runtime.clone()).unwrap();
    let pane: PaneId = "tmux:%30".parse().unwrap();
    let now = jiff::Timestamp::now();
    let rested = now - std::time::Duration::from_secs(3_600);
    let mut agent = AgentState::seed(
        AgentKind::new_unchecked("claude"),
        "verdict-outcomes".into(),
        crate::agents::AgentStatus::Idle,
        rested,
    );
    agent.turn_ended_at = Some(rested);
    let mut config = MachineConfig::default();
    config.agents.hibernate.after = "1m".into();
    config.agents.hibernate.deep_after = "2m".into();
    config.agents.hibernate.unload_after = "off".into();
    admit(true, false).publish(&runtime).unwrap();

    let make_snap = |agents: Vec<AgentState>, pid: Option<u32>| {
        let mut snap =
            crate::store::snapshot::SidebarSnapshot::build_with_agents(id.clone(), agents, now);
        snap.project_root = Some(project.clone());
        if let Some(pid) = pid {
            std::sync::Arc::make_mut(&mut snap.agent_panes).push(
                crate::store::snapshot::PaneAgent {
                    checkout: None,
                    root_lane: false,
                    lane: None,
                    kind: agent.kind.clone(),
                    kind_ordinal: None,
                    name: None,
                    name_explicit: false,
                    profile: None,
                    role: None,
                    channel: None,
                    agent_id: Some(agent.agent_id.clone()),
                    pane_id: pane.clone(),
                    pane_pid: Some(pid),
                    worktree_path: None,
                    worktree_branch: None,
                },
            );
        }
        snap
    };
    let request = HibernateHelperRequest {
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        pane_id: pane.clone(),
        root_pid: 42,
        stage: BatchStage::Freeze,
        planned_past: None,
    };
    let batch = single_batch(id.clone(), Some("build-1"), request.clone());
    let clear = || {
        let _ = std::fs::remove_file(verdicts_path(&runtime));
    };
    let read_agent_verdict = || {
        read_verdicts(&runtime)
            .get(&agent.kind, &agent.agent_id)
            .cloned()
            .unwrap_or_default()
    };

    let scope = make_temp_scope(dir.path(), &id, "verdict");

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
        |_, _, _, _| unreachable!(),
    );
    let v = read_agent_verdict();
    summary.push((
        "agent_missing",
        matches!(
            v.swap,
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
        |_, _, _, _| unreachable!(),
    );
    let v = read_agent_verdict();
    summary.push((
        "pane_mismatch",
        matches!(
            v.swap,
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
        no_scope,
    );
    let v = read_agent_verdict();
    summary.push((
        "no_scope",
        matches!(
            v.swap,
            Some(StageVerdict {
                class: VerdictClass::Structural { .. },
                ..
            })
        ),
        assists.len(),
    ));

    clear();
    let mut assists = Vec::new();
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(snap.clone()),
        |r| assists.push(r),
        |_, _, _, focused| ScopeView {
            scope: Some(scope.clone()),
            provider_pid: 42,
            members: vec![42, 99],
            parents: [(42, ("claude".into(), 1)), (99, ("stray".into(), 1))].into(),
            focused,
        },
    );
    let v = read_agent_verdict();
    summary.push((
        "foreign_process",
        matches!(
            v.swap,
            Some(StageVerdict {
                class: VerdictClass::Transient { .. },
                ..
            })
        ),
        assists.len(),
    ));

    clear();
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
        |_, _, _, focused| ScopeView {
            scope: Some(scope.clone()),
            provider_pid: 42,
            members: vec![42],
            parents: [(42, ("claude".into(), 1))].into(),
            focused,
        },
    );
    let v = read_agent_verdict();
    summary.push((
        "recheck_focused",
        matches!(
            v.swap,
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
        |_, _| None,
        || Ok(snap.clone()),
        |r| assists.push(r),
        |_, _, _, focused| ScopeView {
            scope: Some(scope.clone()),
            provider_pid: 42,
            members: vec![42],
            parents: [(42, ("claude".into(), 1))].into(),
            focused,
        },
        |_, _| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            Err(CgroupErr::FreezeTimeout)
        },
    )
    .unwrap();
    let v = read_agent_verdict();
    let retry_counts_from_settlement = matches!(
        v.swap,
        Some(StageVerdict {
            recorded_at,
            class: VerdictClass::Transient { retry_at, .. },
            ..
        }) if retry_at > recorded_at + std::time::Duration::from_secs(60)
    );
    assert!(
        retry_counts_from_settlement,
        "transient retry_at must count from settlement, not pre-attempt recorded_at: {v:?}"
    );
    summary.push((
        "freeze_error",
        matches!(
            v.swap,
            Some(StageVerdict {
                class: VerdictClass::Transient { .. },
                ..
            })
        ),
        assists.len(),
    ));

    clear();
    let deepen_batch = single_batch(
        id.clone(),
        Some("build-1"),
        HibernateHelperRequest {
            stage: BatchStage::Deepen,
            ..request.clone()
        },
    );
    crate::store::hibernate::record(
        &paths,
        crate::store::hibernate::Entry {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: pane.clone(),
            scope: PathBuf::from("/invalid/scope/path"),
            provider_pid: 42,
            frozen_at: rested,
            anon_at_freeze: 600,
            step: 0,
            wake_error: None,
            reclaimed_bytes: 300,
            stage: crate::store::hibernate::Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    let mut assists = Vec::new();
    execute::run_batch_with(
        &store,
        Some(&project),
        &deepen_batch,
        &config,
        std::time::Duration::from_secs(60),
        |_, _| None,
        || Ok(snap.clone()),
        |r| assists.push(r),
        |_, _, _, _| unreachable!(),
        |_, _| {
            Ok(ReclaimReport {
                before: 100,
                after: 50,
            })
        },
    )
    .unwrap();
    let v = read_agent_verdict();
    summary.push((
        "recorded_scope_err",
        matches!(
            v.swap,
            Some(StageVerdict {
                class: VerdictClass::Transient { .. },
                ..
            })
        ),
        assists.len(),
    ));

    clear();
    let uid = nix::unistd::Uid::current().as_raw();
    let valid_scope = ScopePath::from_cgroup(
        Path::new("/sys/fs/cgroup"),
        &format!(
            "0::/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{}missing.scope",
            scope_prefix(&id)
        ),
    )
    .unwrap();
    crate::store::hibernate::record(
        &paths,
        crate::store::hibernate::Entry {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: pane.clone(),
            scope: valid_scope.as_path().to_path_buf(),
            provider_pid: 42,
            frozen_at: rested,
            anon_at_freeze: 600,
            step: 0,
            wake_error: None,
            reclaimed_bytes: 300,
            stage: crate::store::hibernate::Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    let mut assists = Vec::new();
    run_batch(
        &store,
        &project,
        &deepen_batch,
        &config,
        || Ok(snap.clone()),
        |r| assists.push(r),
        |_, _, _, _| unreachable!(),
    );
    let v = read_agent_verdict();
    summary.push((
        "deepen_none",
        matches!(
            v.swap,
            Some(StageVerdict {
                class: VerdictClass::Transient { .. },
                ..
            })
        ),
        assists.len(),
    ));

    clear();
    let mut unload_cfg = config.clone();
    unload_cfg.agents.hibernate.unload_after = "1m".into();
    admit(false, true).publish(&runtime).unwrap();
    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let _sock = std::os::unix::net::UnixDatagram::bind(&sock_path).unwrap();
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
    let mut pi_agent = agent.clone();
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
        id.clone(),
        Some("build-1"),
        HibernateHelperRequest {
            kind: pi_agent.kind.clone(),
            agent_id: pi_agent.agent_id.clone(),
            pane_id: pane.clone(),
            root_pid: wrapper_pid,
            stage: BatchStage::Unload,
            planned_past: None,
        },
    );
    let mut assists = Vec::new();
    run_batch(
        &store,
        &project,
        &pi_batch,
        &unload_cfg,
        || Ok(pi_snap.clone()),
        |r| assists.push(r),
        |_, _, _, _| unreachable!(),
    );
    drop(child.stdin.take());
    let _ = child.wait();
    let pi_verdict = read_verdicts(&runtime)
        .get(&pi_agent.kind, &pi_agent.agent_id)
        .cloned()
        .unwrap_or_default();
    summary.push((
        "session_persistence_disabled",
        matches!(
            pi_verdict.unload,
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
            ("no_scope", true, 1),
            ("foreign_process", true, 1),
            ("recheck_focused", true, 0),
            ("freeze_error", true, 1),
            ("recorded_scope_err", true, 1),
            ("deepen_none", true, 0),
            ("session_persistence_disabled", true, 1),
        ]
    );
}

fn admit(swap: bool, unload: bool) -> Admission {
    Admission {
        available: swap,
        reason: (!swap).then(|| "no swap".into()),
        unload_available: unload,
        unload_reason: (!unload).then(|| "off".into()),
    }
}

fn no_scope(_: &AgentKind, _: &WorkspaceId, _: u32, focused: bool) -> ScopeView {
    ScopeView {
        scope: None,
        provider_pid: 0,
        members: vec![],
        parents: Default::default(),
        focused,
    }
}

fn run_batch(
    store: &Store,
    project: &Path,
    batch: &HibernateBatchRequest,
    config: &MachineConfig,
    refresh: impl FnMut() -> crate::store::snapshot::Result<crate::store::snapshot::SidebarSnapshot>,
    append_assist: impl FnMut(crate::harness::assist_log::AssistRecord),
    probe: impl FnMut(&AgentKind, &WorkspaceId, u32, bool) -> ScopeView,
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
        probe,
        |_, _| unreachable!(),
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

#[cfg(target_os = "linux")]
fn make_temp_scope(root: &Path, id: &WorkspaceId, suffix: &str) -> ScopePath {
    let uid = nix::unistd::Uid::current().as_raw();
    let scope = ScopePath::from_cgroup(
        root,
        &format!(
            "0::/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{}{suffix}.scope",
            scope_prefix(id)
        ),
    )
    .unwrap();
    std::fs::create_dir_all(scope.as_path()).unwrap();
    std::fs::write(scope.as_path().join("cgroup.freeze"), "0").unwrap();
    std::fs::write(scope.as_path().join("cgroup.events"), "frozen 1\n").unwrap();
    std::fs::write(
        scope.as_path().join("memory.stat"),
        "anon 600\nfile 20\nworkingset_refault_anon 0\nworkingset_refault_file 0\n",
    )
    .unwrap();
    scope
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
    let store = Store::open(paths, runtime.clone()).unwrap();
    admit(true, true).publish(&runtime).unwrap();
    let mut config = MachineConfig::default();
    config.agents.hibernate.enabled = Some(true);
    config.agents.hibernate.after = "1m".into();
    config.agents.hibernate.deep_after = "2m".into();
    config.agents.hibernate.unload_after = "6h".into();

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

#[test]
fn producer_batches_due_agents_under_single_flight_lock_and_verdict_suppression() {
    for count in [10usize, 200usize] {
        let (_dir, project, store, config, mut snapshot) = batch_fixture(count);
        let paths = store.paths();
        let runtime = store.runtime_paths();
        let focused_pane: PaneId = "tmux:%999".parse().unwrap();
        crate::store::hibernate::record(
            paths,
            crate::store::hibernate::Entry {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: "waking-pane".into(),
                pane_id: focused_pane.clone(),
                scope: PathBuf::from("/sys/fs/cgroup/rimz-wake.scope"),
                provider_pid: 9_999,
                frozen_at: snapshot.now - std::time::Duration::from_secs(600),
                anon_at_freeze: 100,
                step: 0,
                wake_error: None,
                reclaimed_bytes: 50,
                stage: crate::store::hibernate::Stage::Swap,
                unloaded_at: None,
                wrapper_pid: None,
                wrapper_start: None,
            },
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
        execute::run_batch_with(
            &store,
            Some(&project),
            &batch,
            &config,
            std::time::Duration::from_secs(60),
            |_, _| panic!("swap-only batch must not call replay_refusal"),
            || Ok(snapshot.clone()),
            |_| {},
            |_, _, _, focused| ScopeView {
                scope: None,
                provider_pid: 0,
                members: vec![],
                parents: Default::default(),
                focused,
            },
            |_, _| unreachable!(),
        )
        .unwrap();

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
            "N={count}: pass 2 after structural NoScope on every agent must spawn zero helpers"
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
        no_scope,
    );
    let recorded_build_id = read_verdicts(runtime)
        .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
        .and_then(|record| record.swap.as_ref())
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

#[cfg(target_os = "linux")]
#[test]
fn batch_helper_orders_swap_before_unload_isolates_errors_and_bounds_wall_time() {
    use crate::harness::assist_log::Assist;
    use crate::proc::cgroup::{CgroupErr, ReclaimReport};
    use std::os::unix::net::UnixDatagram;

    let (dir, project, store, config, mut snapshot) = batch_fixture(4);
    let paths = store.paths();
    let runtime = store.runtime_paths();
    let now = snapshot.now;
    let long_rest = now - std::time::Duration::from_secs(7 * 3600);
    let transcript = dir.path().join("unload.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();

    let agents = std::sync::Arc::make_mut(&mut snapshot.agents);
    agents[0].agent_id = "deepen-err".into();
    agents[1].agent_id = "freeze-err".into();
    agents[2].agent_id = "freeze-ok".into();
    agents[3].agent_id = "unload-fallthrough".into();
    agents[3].last_activity = long_rest;
    agents[3].turn_ended_at = Some(long_rest);
    agents[3].transcript_path = Some(transcript.display().to_string());
    let panes = std::sync::Arc::make_mut(&mut snapshot.agent_panes);
    for (idx, pane) in panes.iter_mut().enumerate() {
        pane.agent_id = Some(agents[idx].agent_id.clone());
    }
    let unload_pane = panes[3].pane_id.clone();
    let sock_path = runtime.wrapper_control_socket_path(&unload_pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let _sock = UnixDatagram::bind(&sock_path).unwrap();

    crate::store::hibernate::record(
        paths,
        crate::store::hibernate::Entry {
            kind: agents[0].kind.clone(),
            agent_id: agents[0].agent_id.clone(),
            pane_id: panes[0].pane_id.clone(),
            scope: PathBuf::from("/invalid/scope"),
            provider_pid: 1_000,
            frozen_at: long_rest,
            anon_at_freeze: 600,
            step: 0,
            wake_error: None,
            reclaimed_bytes: 300,
            stage: crate::store::hibernate::Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();

    let scope_err = make_temp_scope(dir.path(), &paths.workspace_id, "freeze-err");
    let scope_ok = make_temp_scope(dir.path(), &paths.workspace_id, "freeze-ok");
    let scope_unload = make_temp_scope(dir.path(), &paths.workspace_id, "unload-ok");

    let req = |idx: usize, stage: BatchStage| HibernateHelperRequest {
        kind: snapshot.agents[idx].kind.clone(),
        agent_id: snapshot.agents[idx].agent_id.clone(),
        pane_id: snapshot.agent_panes[idx].pane_id.clone(),
        root_pid: snapshot.agent_panes[idx].pane_pid.unwrap(),
        stage,
        planned_past: None,
    };
    let batch = HibernateBatchRequest {
        workspace_id: paths.workspace_id.clone(),
        build_id: Some("build-1".into()),
        requests: vec![
            req(3, BatchStage::Unload),
            req(1, BatchStage::Freeze),
            req(2, BatchStage::Freeze),
            req(0, BatchStage::Deepen),
        ],
    };

    let mut replay_checked = Vec::new();
    let mut assists = Vec::new();
    execute::run_batch_with(
        &store,
        Some(&project),
        &batch,
        &config,
        std::time::Duration::from_secs(60),
        |agent, _| {
            replay_checked.push(agent.agent_id.as_str().to_owned());
            Some("profile changed".into())
        },
        || Ok(snapshot.clone()),
        |record| assists.push(record),
        |_, _, root_pid, focused| {
            let scope = match root_pid {
                1_001 => scope_err.clone(),
                1_002 => scope_ok.clone(),
                1_003 => scope_unload.clone(),
                other => panic!("unexpected probe pid {other}"),
            };
            ScopeView {
                scope: Some(scope),
                provider_pid: root_pid,
                members: vec![root_pid],
                parents: [(root_pid, ("claude".into(), 1))].into(),
                focused,
            }
        },
        |scope, _| {
            if scope.as_path() == scope_err.as_path() {
                Err(CgroupErr::FreezeTimeout)
            } else {
                Ok(ReclaimReport {
                    before: 400,
                    after: 100,
                })
            }
        },
    )
    .unwrap();

    assert_eq!(
        replay_checked,
        vec!["unload-fallthrough"],
        "replay_refusal must be evaluated lazily only for unload candidates"
    );
    let assist_order: Vec<(&str, bool, bool)> = assists
        .iter()
        .map(|record| match &record.assist {
            Assist::Hibernate {
                agent_id,
                frozen,
                error,
                ..
            } => (agent_id.as_str(), *frozen, error.is_some()),
            other => panic!("unexpected assist {other:?}"),
        })
        .collect();
    assert_eq!(
        assist_order,
        vec![
            ("deepen-err", false, true),
            ("freeze-err", false, true),
            ("freeze-ok", true, false),
            ("unload-fallthrough", false, false),
            ("unload-fallthrough", true, false),
        ],
        "swap (deepen, freeze) must walk before unload, isolating errors while freezing later agents"
    );
    let recorded_verdicts = read_verdicts(runtime);
    assert!(matches!(
        recorded_verdicts
            .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
            .and_then(|record| record.swap.as_ref()),
        Some(StageVerdict {
            class: VerdictClass::Transient { .. },
            ..
        })
    ));
    assert!(matches!(
        recorded_verdicts
            .get(&snapshot.agents[1].kind, &snapshot.agents[1].agent_id)
            .and_then(|record| record.swap.as_ref()),
        Some(StageVerdict {
            class: VerdictClass::Transient { .. },
            ..
        })
    ));
    assert_eq!(
        recorded_verdicts
            .get(&snapshot.agents[2].kind, &snapshot.agents[2].agent_id)
            .and_then(|record| record.swap.as_ref()),
        None
    );
    assert!(
        matches!(
            recorded_verdicts
                .get(&snapshot.agents[3].kind, &snapshot.agents[3].agent_id)
                .and_then(|record| record.unload.as_ref()),
            Some(StageVerdict {
                reason,
                class: VerdictClass::RestScoped,
                ..
            }) if *reason == Hold::ResumePreflight { reason: "profile changed".into() }.reason()
        ),
        "ResumePreflight on unload must record a RestScoped verdict in the unload slot: {recorded_verdicts:?}"
    );
    assert_eq!(
        recorded_verdicts
            .get(&snapshot.agents[3].kind, &snapshot.agents[3].agent_id)
            .and_then(|record| record.swap.as_ref()),
        None
    );

    let (_dir2, project2, store2, config2, snapshot2) = batch_fixture(3);
    let mut wall_batch = HibernateBatchRequest {
        workspace_id: store2.paths().workspace_id.clone(),
        build_id: Some("build-1".into()),
        requests: Vec::new(),
    };
    for idx in 0..3 {
        wall_batch.requests.push(HibernateHelperRequest {
            kind: snapshot2.agents[idx].kind.clone(),
            agent_id: snapshot2.agents[idx].agent_id.clone(),
            pane_id: snapshot2.agent_panes[idx].pane_id.clone(),
            root_pid: snapshot2.agent_panes[idx].pane_pid.unwrap(),
            stage: BatchStage::Freeze,
            planned_past: None,
        });
    }
    let mut probed = Vec::new();
    execute::run_batch_with(
        &store2,
        Some(&project2),
        &wall_batch,
        &config2,
        std::time::Duration::ZERO,
        |_, _| None,
        || Ok(snapshot2.clone()),
        |_| {},
        |_, _, root_pid, focused| {
            probed.push(root_pid);
            ScopeView {
                scope: None,
                provider_pid: 0,
                members: vec![],
                parents: Default::default(),
                focused,
            }
        },
        |_, _| unreachable!(),
    )
    .unwrap();
    assert_eq!(
        probed.len(),
        1,
        "wall-time bound must stop between agents, leaving remaining agents for the next pass"
    );
    let wall_verdicts = read_verdicts(store2.runtime_paths());
    assert!(
        matches!(
            wall_verdicts
                .get(&snapshot2.agents[0].kind, &snapshot2.agents[0].agent_id)
                .and_then(|record| record.swap.as_ref()),
            Some(StageVerdict {
                class: VerdictClass::Structural { .. },
                ..
            })
        ),
        "a wall-bounded helper must persist settled verdicts before stopping"
    );
    assert!(
        wall_verdicts
            .get(&snapshot2.agents[1].kind, &snapshot2.agents[1].agent_id)
            .is_none()
            && wall_verdicts
                .get(&snapshot2.agents[2].kind, &snapshot2.agents[2].agent_id)
                .is_none()
    );
    let mut remaining_batch = Vec::new();
    hibernate_idle_agents_with(
        &snapshot2,
        store2.paths(),
        store2.runtime_paths(),
        &config2,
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

#[cfg(target_os = "linux")]
#[test]
fn producer_and_helper_round_trips_keep_swap_and_unload_stages_independent() {
    use crate::proc::cgroup::ReclaimReport;
    use crate::store::hibernate::Stage;
    use std::os::unix::net::UnixDatagram;

    let (dir, project, store, config, mut snapshot) = batch_fixture(1);
    let paths = store.paths();
    let runtime = store.runtime_paths();
    let now = snapshot.now;
    let long_rest = now - std::time::Duration::from_secs(7 * 3600);
    let transcript = dir.path().join("rt-a.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();
    let agent_a = &mut std::sync::Arc::make_mut(&mut snapshot.agents)[0];
    agent_a.last_activity = long_rest;
    agent_a.turn_ended_at = Some(long_rest);
    agent_a.transcript_path = Some(transcript.display().to_string());
    let scope_a = make_temp_scope(dir.path(), &paths.workspace_id, "roundtrip-a");

    let mut spawned = Vec::new();
    hibernate_idle_agents_with(
        &snapshot,
        paths,
        runtime,
        &config,
        &SeatPolicy::default(),
        Some("build-1"),
        |path| {
            spawned.push(HibernateBatchRequest::take_file(path).unwrap());
            true
        },
        |_| {},
    );
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].requests[0].stage, BatchStage::Unload);

    execute::run_batch_with(
        &store,
        Some(&project),
        &spawned[0],
        &config,
        std::time::Duration::from_secs(60),
        |_, _| None,
        || Ok(snapshot.clone()),
        |_| {},
        |_, _, root_pid, focused| ScopeView {
            scope: Some(scope_a.clone()),
            provider_pid: root_pid,
            members: vec![root_pid],
            parents: [(root_pid, ("claude".into(), 1))].into(),
            focused,
        },
        |_, _| {
            Ok(ReclaimReport {
                before: 400,
                after: 100,
            })
        },
    )
    .unwrap();
    let entries = crate::store::hibernate::read(paths);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].stage(), Stage::Swap);

    let mut deepen_snap = snapshot.clone();
    deepen_snap.now = entries[0].frozen_at + std::time::Duration::from_secs(3_600);
    let mut deepen_batches = Vec::new();
    hibernate_idle_agents_with(
        &deepen_snap,
        paths,
        runtime,
        &config,
        &SeatPolicy::default(),
        Some("build-1"),
        |path| {
            deepen_batches.push(HibernateBatchRequest::take_file(path).unwrap());
            true
        },
        |_| {},
    );
    assert_eq!(deepen_batches.len(), 1);
    assert_eq!(
        deepen_batches[0].requests[0].stage,
        BatchStage::Deepen,
        "after refused unload falls through to freeze, later passes deepen without retrying unload"
    );

    let (dir_b, project_b, store_b, config_b, mut snapshot_b) = batch_fixture(1);
    let paths_b = store_b.paths();
    let runtime_b = store_b.runtime_paths();
    let transcript_b = dir_b.path().join("rt-b.jsonl");
    std::fs::write(&transcript_b, "{\"type\":\"turn\"}\n").unwrap();
    let pane_b = snapshot_b.agent_panes[0].pane_id.clone();
    std::sync::Arc::make_mut(&mut snapshot_b.agents)[0].transcript_path =
        Some(transcript_b.display().to_string());
    let sock_path = runtime_b.wrapper_control_socket_path(&pane_b);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let sock = UnixDatagram::bind(&sock_path).unwrap();
    sock.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();

    let mut b_pass1 = Vec::new();
    hibernate_idle_agents_with(
        &snapshot_b,
        paths_b,
        runtime_b,
        &config_b,
        &SeatPolicy::default(),
        Some("build-1"),
        |path| {
            b_pass1.push(HibernateBatchRequest::take_file(path).unwrap());
            true
        },
        |_| {},
    );
    assert_eq!(b_pass1.len(), 1);
    assert_eq!(b_pass1[0].requests[0].stage, BatchStage::Freeze);

    run_batch(
        &store_b,
        &project_b,
        &b_pass1[0],
        &config_b,
        || Ok(snapshot_b.clone()),
        |_| {},
        no_scope,
    );

    let mut b_pass2 = Vec::new();
    hibernate_idle_agents_with(
        &snapshot_b,
        paths_b,
        runtime_b,
        &config_b,
        &SeatPolicy::default(),
        Some("build-1"),
        |path| {
            b_pass2.push(HibernateBatchRequest::take_file(path).unwrap());
            true
        },
        |_| {},
    );
    assert!(
        b_pass2.is_empty(),
        "NoScope swap verdict suppresses further spawns before unload_after"
    );

    let rested_unload = snapshot_b.now - std::time::Duration::from_secs(7 * 3600);
    let agent_b = &mut std::sync::Arc::make_mut(&mut snapshot_b.agents)[0];
    agent_b.last_activity = rested_unload;
    agent_b.turn_ended_at = Some(rested_unload);
    let mut b_pass3 = Vec::new();
    hibernate_idle_agents_with(
        &snapshot_b,
        paths_b,
        runtime_b,
        &config_b,
        &SeatPolicy::default(),
        Some("build-1"),
        |path| {
            b_pass3.push(HibernateBatchRequest::take_file(path).unwrap());
            true
        },
        |_| {},
    );
    assert_eq!(b_pass3.len(), 1);
    assert_eq!(
        b_pass3[0].requests[0].stage,
        BatchStage::Unload,
        "swap-refused NoScope agent must still unload once unload_after passes"
    );

    let responder_paths = paths_b.clone();
    let responder = std::thread::spawn(move || {
        let mut buf = [0u8; 4];
        let (len, _) = sock.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..len], b"u");
        let mut entry = crate::store::hibernate::read(&responder_paths)
            .into_iter()
            .next()
            .expect("unloading entry present");
        entry.stage = Stage::Unloaded;
        entry.unloaded_at = Some(jiff::Timestamp::now());
        entry.wrapper_pid = Some(std::process::id());
        crate::store::hibernate::record(&responder_paths, entry).unwrap();
    });
    let mut unload_assists = Vec::new();
    run_batch(
        &store_b,
        &project_b,
        &b_pass3[0],
        &config_b,
        || Ok(snapshot_b.clone()),
        |record| unload_assists.push(record),
        |_, _, _, _| unreachable!(),
    );
    responder.join().unwrap();
    assert_eq!(unload_assists.len(), 1);
    assert_eq!(
        crate::store::hibernate::read(paths_b)[0].stage(),
        Stage::Unloaded
    );
    let verdict_b = read_verdicts(runtime_b)
        .get(&snapshot_b.agents[0].kind, &snapshot_b.agents[0].agent_id)
        .cloned()
        .unwrap_or_default();
    assert!(matches!(
        verdict_b.swap,
        Some(StageVerdict {
            class: VerdictClass::Structural { .. },
            ..
        })
    ));
    assert_eq!(verdict_b.unload, None);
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
                stage: BatchStage::Freeze,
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
        |_, _, _, _| panic!("held lock must not probe"),
        |_, _| panic!("held lock must not reclaim"),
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

#[cfg(target_os = "linux")]
#[test]
fn verdicts_live_in_one_workspace_file_cached_once_per_pass_and_pruned_on_write() {
    let (dir, project, store, config, snapshot) = batch_fixture(4);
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
                stage: BatchStage::Freeze,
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
        no_scope,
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
    assert!(raw.get(&key0).and_then(|v| v.get("swap")).is_some());
    assert!(raw.get(&key1).and_then(|v| v.get("swap")).is_some());

    let policy = Policy::lenient(&config, &SeatPolicy::default());
    let admission = Admission::read(runtime);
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
    assert_eq!(
        plan_agent_action(
            &snapshot.agents[0],
            &snapshot.agents,
            None,
            &snapshot.agent_panes[0].pane_id,
            false,
            &policy,
            &admission,
            &reads,
            &id0,
            snapshot.now,
        ),
        None
    );
    assert!(
        reads.focus_anchor.get().is_none() && reads.workspace_wake_stamp.get().is_none(),
        "verdict lookup must run before common_holds so suppressed agents skip per-pane and hold reads"
    );

    std::fs::remove_file(&single_path).unwrap();
    assert_eq!(
        plan_agent_action(
            &snapshot.agents[1],
            &snapshot.agents,
            None,
            &snapshot.agent_panes[1].pane_id,
            false,
            &policy,
            &admission,
            &reads,
            &id1,
            snapshot.now,
        ),
        None,
        "RuntimeReads must reuse the verdict file read once per pass without re-reading disk"
    );
    assert_eq!(
        plan_agent_action(
            &snapshot.agents[1],
            &snapshot.agents,
            None,
            &snapshot.agent_panes[1].pane_id,
            false,
            &policy,
            &admission,
            &RuntimeReads::new(runtime),
            &id1,
            snapshot.now,
        ),
        Some(ProducerAction::Swap(SwapAction::Freeze)),
        "a fresh pass sees the deleted verdict file"
    );

    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(snapshot.clone()),
        |_| {},
        no_scope,
    );
    let req2 = HibernateHelperRequest {
        kind: snapshot.agents[2].kind.clone(),
        agent_id: snapshot.agents[2].agent_id.clone(),
        pane_id: snapshot.agent_panes[2].pane_id.clone(),
        root_pid: snapshot.agent_panes[2].pane_pid.unwrap(),
        stage: BatchStage::Freeze,
        planned_past: None,
    };
    let batch2 = single_batch(paths.workspace_id.clone(), Some("build-1"), req2);
    run_batch(
        &store,
        &project,
        &batch2,
        &config,
        || {
            Err(crate::store::snapshot::SnapshotErr::Io {
                path: PathBuf::from("snapshot"),
                source: std::io::Error::other("transient snapshot read failure"),
            })
        },
        |_| {},
        no_scope,
    );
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
        stage: BatchStage::Freeze,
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
        no_scope,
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
            after_prune
                .get(&snapshot.agents[3].kind, &snapshot.agents[3].agent_id)
                .and_then(|v| v.swap.as_ref()),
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
    let scope1 = make_temp_scope(dir.path(), &paths.workspace_id, "agent-1");
    let root_pid1 = snapshot.agent_panes[1].pane_pid.unwrap();
    let req1 = HibernateHelperRequest {
        kind: snapshot.agents[1].kind.clone(),
        agent_id: snapshot.agents[1].agent_id.clone(),
        pane_id: snapshot.agent_panes[1].pane_id.clone(),
        root_pid: root_pid1,
        stage: BatchStage::Freeze,
        planned_past: None,
    };
    execute::run_batch_with(
        &store,
        Some(&project),
        &single_batch(paths.workspace_id.clone(), Some("build-2"), req1),
        &config,
        std::time::Duration::from_secs(60),
        |_, _| None,
        || Ok(only_one.clone()),
        |_| {},
        |_, _, root_pid, focused| ScopeView {
            scope: Some(scope1.clone()),
            provider_pid: root_pid,
            members: vec![root_pid],
            parents: [(root_pid, ("claude".into(), 1))].into(),
            focused,
        },
        |_, _| {
            Ok(crate::proc::cgroup::ReclaimReport {
                before: 400,
                after: 100,
            })
        },
    )
    .unwrap();
    assert!(
        !single_path.exists(),
        "clearing the last remaining verdict after pruning gone agents must unlink verdicts.json"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn assist_dedupe_survives_routine_refusals_across_swap_and_unload() {
    use crate::proc::cgroup::ReclaimReport;
    use crate::store::run::RunStatus;
    use std::os::unix::net::UnixDatagram;

    let (dir, project, store, mut config, snapshot) = batch_fixture(1);
    let paths = store.paths();
    let runtime = store.runtime_paths();
    config.agents.hibernate.unload_after = "off".into();
    admit(true, false).publish(runtime).unwrap();
    let scope = make_temp_scope(dir.path(), &paths.workspace_id, "dedupe-swap");
    let pane = snapshot.agent_panes[0].pane_id.clone();
    let root_pid = snapshot.agent_panes[0].pane_pid.unwrap();
    let batch = single_batch(
        paths.workspace_id.clone(),
        Some("build-1"),
        HibernateHelperRequest {
            kind: snapshot.agents[0].kind.clone(),
            agent_id: snapshot.agents[0].agent_id.clone(),
            pane_id: pane.clone(),
            root_pid,
            stage: BatchStage::Freeze,
            planned_past: None,
        },
    );
    let expire_transient_retry = |rt: &crate::RuntimePaths, slot: StageSlot| {
        let mut verdicts = read_verdicts(rt);
        let key = verdict_key(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id);
        let entry = verdicts.0.get_mut(&key).expect("verdict entry present");
        let stage = entry.slot_mut(slot).as_mut().expect("slot verdict present");
        if let VerdictClass::Transient { retry_at, .. } = &mut stage.class {
            *retry_at = jiff::Timestamp::now() - std::time::Duration::from_secs(1);
        }
        crate::disk::atomic::write_temp_then_rename_cache(&verdicts_path(rt), &verdicts).unwrap();
    };
    let foreign_probe = |_: &AgentKind, _: &WorkspaceId, pid: u32, focused: bool| ScopeView {
        scope: Some(scope.clone()),
        provider_pid: pid,
        members: vec![pid, 99],
        parents: [(pid, ("claude".into(), 1)), (99, ("stray".into(), 1))].into(),
        focused,
    };
    let clean_probe = |_: &AgentKind, _: &WorkspaceId, pid: u32, focused: bool| ScopeView {
        scope: Some(scope.clone()),
        provider_pid: pid,
        members: vec![pid],
        parents: [(pid, ("claude".into(), 1))].into(),
        focused,
    };

    let mut swap_assists = Vec::new();
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(snapshot.clone()),
        |record| swap_assists.push(record),
        foreign_probe,
    );
    assert_eq!(swap_assists.len(), 1, "{swap_assists:?}");

    expire_transient_retry(runtime, StageSlot::Swap);
    let mut focused_snap = snapshot.clone();
    focused_snap.focused_pane = Some(pane.clone());
    let mut refresh_calls = 0usize;
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || {
            refresh_calls += 1;
            if refresh_calls == 1 {
                Ok(snapshot.clone())
            } else {
                Ok(focused_snap.clone())
            }
        },
        |record| swap_assists.push(record),
        clean_probe,
    );
    assert_eq!(
        swap_assists.len(),
        1,
        "routine Focused refusal must not append an assist: {swap_assists:?}"
    );
    let after_routine = read_verdicts(runtime)
        .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
        .and_then(|record| record.swap.clone());
    assert!(
        matches!(
            after_routine,
            Some(StageVerdict {
                class: VerdictClass::Transient { attempts: 2, .. },
                ..
            })
        ),
        "routine refusal must still advance transient attempts: {after_routine:?}"
    );

    expire_transient_retry(runtime, StageSlot::Swap);
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(snapshot.clone()),
        |record| swap_assists.push(record),
        foreign_probe,
    );
    assert_eq!(
        swap_assists.len(),
        1,
        "ForeignProcess after routine refusal must not append a duplicate assist: {swap_assists:?}"
    );

    expire_transient_retry(runtime, StageSlot::Swap);
    execute::run_batch_with(
        &store,
        Some(&project),
        &batch,
        &config,
        std::time::Duration::from_secs(60),
        |_, _| None,
        || Ok(snapshot.clone()),
        |record| swap_assists.push(record),
        clean_probe,
        |_, _| {
            Ok(ReclaimReport {
                before: 400,
                after: 100,
            })
        },
    )
    .unwrap();
    assert_eq!(
        swap_assists.len(),
        2,
        "successful freeze appends its assist and clears memory: {swap_assists:?}"
    );
    crate::store::hibernate::withdraw(
        paths,
        &snapshot.agents[0].kind,
        &snapshot.agents[0].agent_id,
    )
    .unwrap();
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(snapshot.clone()),
        |record| swap_assists.push(record),
        foreign_probe,
    );
    assert_eq!(
        swap_assists.len(),
        3,
        "after Entered cleared the slot, a later ForeignProcess appends an assist again: {swap_assists:?}"
    );

    let (dir_u, project_u, store_u, mut config_u, mut snap_u) = batch_fixture(1);
    let paths_u = store_u.paths();
    let runtime_u = store_u.runtime_paths();
    config_u.agents.hibernate.unload_after = "1m".into();
    admit(false, true).publish(runtime_u).unwrap();
    let transcript = dir_u.path().join("dedupe-unload.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();
    let now_u = jiff::Timestamp::now();
    let rested_1 = now_u - std::time::Duration::from_secs(600);
    let agent_u = &mut std::sync::Arc::make_mut(&mut snap_u.agents)[0];
    agent_u.name = Some("step".into());
    agent_u.launch_id = Some("launch_dedupe".into());
    agent_u.last_activity = rested_1;
    agent_u.turn_ended_at = Some(rested_1);
    agent_u.worktree_path = Some(project_u.display().to_string());
    agent_u.transcript_path = Some(transcript.display().to_string());
    let pane_u = snap_u.agent_panes[0].pane_id.clone();
    let sock_path = runtime_u.wrapper_control_socket_path(&pane_u);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let _sock = UnixDatagram::bind(&sock_path).unwrap();
    let run = TestRun::new(
        &paths_u.workspace_id,
        &snap_u.agents[0].kind,
        &project_u,
        RunStatus::Running,
    )
    .session()
    .workflow_step("step", "launch_dedupe")
    .build();
    crate::harness::run::create(paths_u, &run).unwrap();
    let batch_u = single_batch(
        paths_u.workspace_id.clone(),
        Some("build-1"),
        HibernateHelperRequest {
            kind: snap_u.agents[0].kind.clone(),
            agent_id: snap_u.agents[0].agent_id.clone(),
            pane_id: pane_u.clone(),
            root_pid: snap_u.agent_panes[0].pane_pid.unwrap(),
            stage: BatchStage::Unload,
            planned_past: None,
        },
    );

    let mut unload_assists = Vec::new();
    run_batch(
        &store_u,
        &project_u,
        &batch_u,
        &config_u,
        || Ok(snap_u.clone()),
        |record| unload_assists.push(record),
        |_, _, _, _| unreachable!(),
    );
    assert_eq!(unload_assists.len(), 1, "{unload_assists:?}");

    let mut verdicts_u = read_verdicts(runtime_u);
    let key_u = verdict_key(&snap_u.agents[0].kind, &snap_u.agents[0].agent_id);
    verdicts_u
        .0
        .get_mut(&key_u)
        .unwrap()
        .unload
        .as_mut()
        .unwrap()
        .recorded_at = now_u - std::time::Duration::from_secs(300);
    crate::disk::atomic::write_temp_then_rename_cache(&verdicts_path(runtime_u), &verdicts_u)
        .unwrap();

    let rested_2 = now_u - std::time::Duration::from_secs(120);
    let agent_u = &mut std::sync::Arc::make_mut(&mut snap_u.agents)[0];
    agent_u.last_activity = rested_2;
    agent_u.turn_ended_at = Some(rested_2);
    let mut focused_snap_u = snap_u.clone();
    focused_snap_u.focused_pane = Some(pane_u.clone());
    let mut u_refresh_calls = 0usize;
    run_batch(
        &store_u,
        &project_u,
        &batch_u,
        &config_u,
        || {
            u_refresh_calls += 1;
            if u_refresh_calls == 1 {
                Ok(snap_u.clone())
            } else {
                Ok(focused_snap_u.clone())
            }
        },
        |record| unload_assists.push(record),
        |_, _, _, _| unreachable!(),
    );
    assert_eq!(unload_assists.len(), 1, "{unload_assists:?}");

    let mut verdicts_u = read_verdicts(runtime_u);
    if let VerdictClass::Transient { retry_at, .. } = &mut verdicts_u
        .0
        .get_mut(&key_u)
        .unwrap()
        .unload
        .as_mut()
        .unwrap()
        .class
    {
        *retry_at = jiff::Timestamp::now() - std::time::Duration::from_secs(1);
    }
    crate::disk::atomic::write_temp_then_rename_cache(&verdicts_path(runtime_u), &verdicts_u)
        .unwrap();

    run_batch(
        &store_u,
        &project_u,
        &batch_u,
        &config_u,
        || Ok(snap_u.clone()),
        |record| unload_assists.push(record),
        |_, _, _, _| unreachable!(),
    );
    assert_eq!(
        unload_assists.len(),
        1,
        "SupervisedRun across a new rest and intervening routine refusal must not repeat its assist: {unload_assists:?}"
    );
    let final_unload = read_verdicts(runtime_u)
        .get(&snap_u.agents[0].kind, &snap_u.agents[0].agent_id)
        .and_then(|record| record.unload.clone());
    assert!(
        matches!(
            final_unload,
            Some(StageVerdict {
                class: VerdictClass::RestScoped,
                ..
            })
        ),
        "final unload verdict must be RestScoped: {final_unload:?}"
    );
}

#[test]
fn pre_plan_early_returns_leave_standing_latches_unchanged() {
    let (dir, project, store, mut config, snapshot) = batch_fixture(1);
    let paths = store.paths();
    let runtime = store.runtime_paths();
    config.agents.hibernate.unload_after = "off".into();
    admit(true, false).publish(runtime).unwrap();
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
            stage: BatchStage::Freeze,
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
        no_scope,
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
        |_, _, _, _| unreachable!(),
        |_, _| unreachable!(),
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
        |_, _, _, _| unreachable!(),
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
        |_, _, _, _| unreachable!(),
    );
    assert_eq!(
        std::fs::read(verdicts_path(runtime)).unwrap(),
        before_bytes,
        "missing agent early return must leave structural verdicts.json byte-identical"
    );

    run_batch(
        &store,
        &project,
        &live_batch,
        &config,
        || {
            Err(crate::store::snapshot::SnapshotErr::Io {
                path: PathBuf::from("snapshot"),
                source: std::io::Error::other("snapshot error"),
            })
        },
        |_| {},
        |_, _, _, _| unreachable!(),
    );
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
        "producer must keep suppressing structural swap verdict after stale early returns: {spawned:?}"
    );

    let mut unload_cfg = config.clone();
    unload_cfg.agents.hibernate.unload_after = "1m".into();
    admit(false, true).publish(runtime).unwrap();
    let transcript = dir.path().join("early-rest-scoped.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();
    let mut unload_snap = snapshot.clone();
    let now_u = jiff::Timestamp::now();
    let rested_1 = now_u - std::time::Duration::from_secs(600);
    let agent_u = &mut std::sync::Arc::make_mut(&mut unload_snap.agents)[0];
    agent_u.last_activity = rested_1;
    agent_u.turn_ended_at = Some(rested_1);
    agent_u.worktree_path = Some(project.display().to_string());
    agent_u.transcript_path = Some(transcript.display().to_string());
    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let _sock = std::os::unix::net::UnixDatagram::bind(&sock_path).unwrap();
    let unload_batch = single_batch(
        paths.workspace_id.clone(),
        Some("build-1"),
        HibernateHelperRequest {
            stage: BatchStage::Unload,
            ..live_batch.requests[0].clone()
        },
    );
    execute::run_batch_with(
        &store,
        Some(&project),
        &unload_batch,
        &unload_cfg,
        std::time::Duration::from_secs(60),
        |agent, peers| {
            assert_eq!(peers.len(), unload_snap.agents.len());
            assert!(peers.iter().any(|peer| {
                peer.agent_id == agent.agent_id && peer.turn_ended_at == Some(rested_1)
            }));
            Some("profile changed".into())
        },
        || Ok(unload_snap.clone()),
        |_| {},
        |_, _, _, _| unreachable!(),
        |_, _| unreachable!(),
    )
    .unwrap();
    let before_rest_bytes = std::fs::read(verdicts_path(runtime)).unwrap();
    let stale_unload_batch = single_batch(
        paths.workspace_id.clone(),
        Some("build-1"),
        HibernateHelperRequest {
            root_pid: live_pid + 99,
            ..unload_batch.requests[0].clone()
        },
    );
    execute::run_batch_with(
        &store,
        Some(&project),
        &stale_unload_batch,
        &unload_cfg,
        std::time::Duration::from_secs(60),
        |_, _| unreachable!(),
        || Ok(unload_snap.clone()),
        |_| {},
        |_, _, _, _| unreachable!(),
        |_, _| unreachable!(),
    )
    .unwrap();
    assert_eq!(
        std::fs::read(verdicts_path(runtime)).unwrap(),
        before_rest_bytes,
        "stale early return must leave RestScoped unload verdicts.json byte-identical"
    );

    let mut verdicts_u = read_verdicts(runtime);
    let key_u = verdict_key(&unload_snap.agents[0].kind, &unload_snap.agents[0].agent_id);
    verdicts_u
        .0
        .get_mut(&key_u)
        .unwrap()
        .unload
        .as_mut()
        .unwrap()
        .recorded_at = now_u - std::time::Duration::from_secs(300);
    crate::disk::atomic::write_temp_then_rename_cache(&verdicts_path(runtime), &verdicts_u)
        .unwrap();
    let mut focused_unload_snap = unload_snap.clone();
    let rested_2 = now_u - std::time::Duration::from_secs(120);
    let focused_agent = &mut std::sync::Arc::make_mut(&mut focused_unload_snap.agents)[0];
    focused_agent.last_activity = rested_2;
    focused_agent.turn_ended_at = Some(rested_2);
    focused_unload_snap.focused_pane = Some(pane.clone());
    execute::run_batch_with(
        &store,
        Some(&project),
        &unload_batch,
        &unload_cfg,
        std::time::Duration::from_secs(60),
        |_, _| unreachable!(),
        || Ok(focused_unload_snap.clone()),
        |_| {},
        |_, _, _, _| unreachable!(),
        |_, _| unreachable!(),
    )
    .unwrap();
    let replanned = read_verdicts(runtime)
        .get(&unload_snap.agents[0].kind, &unload_snap.agents[0].agent_id)
        .and_then(|record| record.unload.clone());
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

#[cfg(target_os = "linux")]
#[test]
fn shared_debt_unload_refusal_settles_both_slots_in_one_helper_run() {
    use std::os::unix::net::UnixDatagram;

    let (dir, project, store, config, mut snapshot) = batch_fixture(1);
    let paths = store.paths();
    let runtime = store.runtime_paths();
    let now = snapshot.now;
    let long_rest = now - std::time::Duration::from_secs(7 * 3600);
    let transcript = dir.path().join("debt.jsonl");
    std::fs::write(&transcript, "{\"type\":\"turn\"}\n").unwrap();
    let agent = &mut std::sync::Arc::make_mut(&mut snapshot.agents)[0];
    agent.last_activity = long_rest;
    agent.turn_ended_at = Some(long_rest);
    agent.worktree_path = Some(project.display().to_string());
    agent.transcript_path = Some(transcript.display().to_string());
    let pane = snapshot.agent_panes[0].pane_id.clone();
    let sock_path = runtime.wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let _sock = UnixDatagram::bind(&sock_path).unwrap();
    let scope = make_temp_scope(dir.path(), &paths.workspace_id, "shared-debt");

    store
        .queue_message(
            &crate::store::message::MessageRecord::new(
                paths.workspace_id.clone(),
                &snapshot.agents[0],
                "hold both stages".into(),
                crate::store::message::DeliveryGate::Done,
            ),
            "rimz-test",
        )
        .unwrap();

    let mut pass1 = Vec::new();
    hibernate_idle_agents_with(
        &snapshot,
        paths,
        runtime,
        &config,
        &SeatPolicy::default(),
        Some("build-1"),
        |path| {
            pass1.push(HibernateBatchRequest::take_file(path).unwrap());
            true
        },
        |_| {},
    );
    assert_eq!(pass1.len(), 1);
    assert_eq!(pass1[0].requests[0].stage, BatchStage::Unload);

    let mut assists = Vec::new();
    run_batch(
        &store,
        &project,
        &pass1[0],
        &config,
        || Ok(snapshot.clone()),
        |record| assists.push(record),
        |_, _, pid, focused| ScopeView {
            scope: Some(scope.clone()),
            provider_pid: pid,
            members: vec![pid],
            parents: [(pid, ("claude".into(), 1))].into(),
            focused,
        },
    );
    assert!(
        assists.is_empty(),
        "Message debt emits no assist: {assists:?}"
    );
    let verdict = read_verdicts(runtime)
        .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
        .cloned()
        .unwrap_or_default();
    assert!(
        matches!(
            verdict.unload,
            Some(StageVerdict {
                ref reason,
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if reason == "Message"
        ),
        "unload slot must record transient Message verdict: {verdict:?}"
    );
    assert!(
        matches!(
            verdict.swap,
            Some(StageVerdict {
                ref reason,
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if reason == "Message"
        ),
        "swap slot must also settle transient Message verdict in the same helper run: {verdict:?}"
    );

    let mut pass2 = Vec::new();
    hibernate_idle_agents_with(
        &snapshot,
        paths,
        runtime,
        &config,
        &SeatPolicy::default(),
        Some("build-1"),
        |path| {
            pass2.push(path.to_path_buf());
            true
        },
        |_| {},
    );
    assert!(
        pass2.is_empty(),
        "next producer pass must queue nothing once both slots are settled: {pass2:?}"
    );

    let (dir_err, project_err, store_err, config_err, mut snap_err) = batch_fixture(1);
    let paths_err = store_err.paths();
    let runtime_err = store_err.runtime_paths();
    let transcript_err = dir_err.path().join("err.jsonl");
    std::fs::write(&transcript_err, "{\"type\":\"turn\"}\n").unwrap();
    let agent_err = &mut std::sync::Arc::make_mut(&mut snap_err.agents)[0];
    agent_err.last_activity = long_rest;
    agent_err.turn_ended_at = Some(long_rest);
    agent_err.worktree_path = Some(project_err.display().to_string());
    agent_err.transcript_path = Some(transcript_err.display().to_string());
    let pane_err = snap_err.agent_panes[0].pane_id.clone();
    let sock_err = runtime_err.wrapper_control_socket_path(&pane_err);
    std::fs::create_dir_all(sock_err.parent().unwrap()).unwrap();
    let _sock_err = UnixDatagram::bind(&sock_err).unwrap();
    std::fs::create_dir_all(&paths_err.hibernation).unwrap();
    let batch_err = single_batch(
        paths_err.workspace_id.clone(),
        Some("build-1"),
        HibernateHelperRequest {
            kind: snap_err.agents[0].kind.clone(),
            agent_id: snap_err.agents[0].agent_id.clone(),
            pane_id: pane_err,
            root_pid: snap_err.agent_panes[0].pane_pid.unwrap(),
            stage: BatchStage::Unload,
            planned_past: None,
        },
    );
    let mut err_assists = Vec::new();
    let mut probe_called = false;
    run_batch(
        &store_err,
        &project_err,
        &batch_err,
        &config_err,
        || Ok(snap_err.clone()),
        |record| err_assists.push(record),
        |_, _, _, _| {
            probe_called = true;
            unreachable!()
        },
    );
    assert!(!probe_called, "unload Err must not fall through to swap");
    assert_eq!(err_assists.len(), 1, "{err_assists:?}");
    let err_verdict = read_verdicts(runtime_err)
        .get(&snap_err.agents[0].kind, &snap_err.agents[0].agent_id)
        .cloned()
        .unwrap_or_default();
    assert!(
        matches!(
            err_verdict.unload,
            Some(StageVerdict {
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            })
        ),
        "unload Err must record transient unload verdict: {err_verdict:?}"
    );
    assert_eq!(
        err_verdict.swap, None,
        "unload Err must leave the swap slot untouched"
    );
}

#[test]
fn swap_verdict_older_than_entry_does_not_block_deepening() {
    let (_dir, store, agent, _policy, _scope) = decision_fixture();
    let runtime = store.runtime_paths();
    let pane: PaneId = "tmux:%3".parse().unwrap();
    let mut config = MachineConfig::default();
    config.agents.hibernate.after = "10s".into();
    config.agents.hibernate.deep_after = "40s".into();
    config.agents.hibernate.unload_after = "off".into();
    let policy = Policy::new(&config, &SeatPolicy::default()).unwrap();
    let admission = admit(true, false);
    let t = |secs: i64| jiff::Timestamp::from_second(10_000 + secs).unwrap();
    let identity = StructuralIdentity::from_agent(&agent, &pane, 42, Some("build-1"));
    let entry = crate::store::hibernate::Entry {
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        pane_id: pane.clone(),
        scope: PathBuf::from("/sys/fs/cgroup/rimz-test.scope"),
        provider_pid: 42,
        frozen_at: t(2_000),
        anon_at_freeze: 600,
        step: 0,
        wake_error: None,
        reclaimed_bytes: 300,
        stage: crate::store::hibernate::Stage::Swap,
        unloaded_at: None,
        wrapper_pid: None,
        wrapper_start: None,
    };

    execute::record_verdict_slot(
        runtime,
        &agent.kind,
        &agent.agent_id,
        StageSlot::Swap,
        "NoScope",
        execute::VerdictInput::Structural(identity.clone()),
        t(1_900),
    );
    assert_eq!(
        plan_swap_action(
            &agent,
            &[],
            Some(&entry),
            &pane,
            false,
            &policy,
            &admission,
            &RuntimeReads::new(runtime),
            &identity,
            t(2_030),
        ),
        Some(SwapAction::Deepen { step: 1 }),
        "an older structural swap verdict must not block deepening an existing entry"
    );

    execute::record_verdict_slot(
        runtime,
        &agent.kind,
        &agent.agent_id,
        StageSlot::Swap,
        "NoScope",
        execute::VerdictInput::Structural(identity.clone()),
        t(2_000),
    );
    assert_eq!(
        plan_swap_action(
            &agent,
            &[],
            Some(&entry),
            &pane,
            false,
            &policy,
            &admission,
            &RuntimeReads::new(runtime),
            &identity,
            t(2_030),
        ),
        None,
        "a verdict recorded at entry.frozen_at must still suppress deepening"
    );

    execute::record_verdict_slot(
        runtime,
        &agent.kind,
        &agent.agent_id,
        StageSlot::Swap,
        "deepen skipped",
        execute::VerdictInput::Transient {
            agent_rested_at: Some(rested_at(&agent)),
        },
        t(2_030),
    );
    assert_eq!(
        plan_swap_action(
            &agent,
            &[],
            Some(&entry),
            &pane,
            false,
            &policy,
            &admission,
            &RuntimeReads::new(runtime),
            &identity,
            t(2_050),
        ),
        None,
        "a transient verdict recorded after the entry must still suppress deepening"
    );
    assert_eq!(
        plan_swap_action(
            &agent,
            &[],
            Some(&entry),
            &pane,
            false,
            &policy,
            &admission,
            &RuntimeReads::new(runtime),
            &identity,
            t(2_090),
        ),
        Some(SwapAction::Deepen { step: 1 }),
        "deepening retries once the post-entry transient backoff elapses"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn under_lock_scope_mismatch_records_transient_verdict_without_assist() {
    use std::os::unix::net::UnixDatagram;

    let (dir, project, store, mut config, snapshot) = batch_fixture(1);
    let paths = store.paths();
    let runtime = store.runtime_paths();
    config.agents.hibernate.unload_after = "off".into();
    admit(true, false).publish(runtime).unwrap();
    let scope_a = make_temp_scope(dir.path(), &paths.workspace_id, "mismatch-a");
    let scope_b = make_temp_scope(dir.path(), &paths.workspace_id, "mismatch-b");
    let pane = snapshot.agent_panes[0].pane_id.clone();
    let root_pid = snapshot.agent_panes[0].pane_pid.unwrap();
    let batch = single_batch(
        paths.workspace_id.clone(),
        Some("build-1"),
        HibernateHelperRequest {
            kind: snapshot.agents[0].kind.clone(),
            agent_id: snapshot.agents[0].agent_id.clone(),
            pane_id: pane.clone(),
            root_pid,
            stage: BatchStage::Freeze,
            planned_past: None,
        },
    );

    let mut probe_calls = 0usize;
    let mut assists = Vec::new();
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(snapshot.clone()),
        |record| assists.push(record),
        |_, _, pid, focused| {
            probe_calls += 1;
            if probe_calls == 1 {
                ScopeView {
                    scope: Some(scope_a.clone()),
                    provider_pid: pid,
                    members: vec![pid],
                    parents: [(pid, ("claude".into(), 1))].into(),
                    focused,
                }
            } else {
                ScopeView {
                    scope: Some(scope_b.clone()),
                    provider_pid: pid + 1,
                    members: vec![pid + 1],
                    parents: [(pid + 1, ("claude".into(), 1))].into(),
                    focused,
                }
            }
        },
    );
    assert_eq!(probe_calls, 2);
    assert!(
        assists.is_empty(),
        "under-lock scope mismatch must not append an assist: {assists:?}"
    );
    assert!(crate::store::hibernate::read(paths).is_empty());
    let verdict = read_verdicts(runtime)
        .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
        .and_then(|record| record.swap.clone());
    assert!(
        matches!(
            verdict,
            Some(StageVerdict {
                ref reason,
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if reason == "ScopeChanged" && reason != "NoScope"
        ),
        "under-lock scope mismatch must record a transient verdict distinct from NoScope: {verdict:?}"
    );

    let _ = std::fs::remove_file(verdicts_path(runtime));
    let mut pid_probe_calls = 0usize;
    run_batch(
        &store,
        &project,
        &batch,
        &config,
        || Ok(snapshot.clone()),
        |record| assists.push(record),
        |_, _, pid, focused| {
            pid_probe_calls += 1;
            let active_pid = if pid_probe_calls == 1 { pid } else { pid + 1 };
            ScopeView {
                scope: Some(scope_a.clone()),
                provider_pid: active_pid,
                members: vec![active_pid],
                parents: [(active_pid, ("claude".into(), 1))].into(),
                focused,
            }
        },
    );
    assert_eq!(pid_probe_calls, 2);
    assert!(assists.is_empty());
    let pid_verdict = read_verdicts(runtime)
        .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
        .and_then(|record| record.swap.clone());
    assert!(
        matches!(
            pid_verdict,
            Some(StageVerdict {
                ref reason,
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if reason == "ScopeChanged"
        ),
        "provider-pid-only mismatch must also record transient ScopeChanged: {pid_verdict:?}"
    );

    let (dir_u, project_u, store_u, mut config_u, mut snap_u) = batch_fixture(1);
    let paths_u = store_u.paths();
    let runtime_u = store_u.runtime_paths();
    config_u.agents.hibernate.unload_after = "1m".into();
    admit(false, true).publish(runtime_u).unwrap();
    let transcript_u = dir_u.path().join("nudge.jsonl");
    std::fs::write(&transcript_u, "{\"type\":\"turn\"}\n").unwrap();
    let agent_u = &mut std::sync::Arc::make_mut(&mut snap_u.agents)[0];
    agent_u.worktree_path = Some(project_u.display().to_string());
    agent_u.transcript_path = Some(transcript_u.display().to_string());
    let pane_u = snap_u.agent_panes[0].pane_id.clone();
    let sock_path = runtime_u.wrapper_control_socket_path(&pane_u);
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let _receiver = UnixDatagram::bind(&sock_path).unwrap();
    let filler = UnixDatagram::unbound().unwrap();
    filler.set_nonblocking(true).unwrap();
    let mut filled = false;
    for _ in 0..8_192 {
        if filler.send_to(&[0u8; 512], &sock_path).is_err() {
            filled = true;
            break;
        }
    }
    assert!(filled, "datagram queue must saturate to test EAGAIN nudge");
    assert!(
        wrapper_control_socket_live(runtime_u, &pane_u),
        "connect liveness probe must still succeed while datagram queue is full"
    );
    let unload_batch = single_batch(
        paths_u.workspace_id.clone(),
        Some("build-1"),
        HibernateHelperRequest {
            kind: snap_u.agents[0].kind.clone(),
            agent_id: snap_u.agents[0].agent_id.clone(),
            pane_id: pane_u,
            root_pid: snap_u.agent_panes[0].pane_pid.unwrap(),
            stage: BatchStage::Unload,
            planned_past: None,
        },
    );
    let mut nudge_assists = Vec::new();
    run_batch(
        &store_u,
        &project_u,
        &unload_batch,
        &config_u,
        || Ok(snap_u.clone()),
        |record| nudge_assists.push(record),
        |_, _, _, _| unreachable!(),
    );
    assert!(
        nudge_assists.is_empty(),
        "failed wrapper nudge on live socket must not append an assist: {nudge_assists:?}"
    );
    assert!(crate::store::hibernate::read(paths_u).is_empty());
    let nudge_verdict = read_verdicts(runtime_u)
        .get(&snap_u.agents[0].kind, &snap_u.agents[0].agent_id)
        .and_then(|record| record.unload.clone());
    assert!(
        matches!(
            nudge_verdict,
            Some(StageVerdict {
                ref reason,
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if reason == "WrapperNudgeFailed"
        ),
        "failed wrapper nudge must record transient WrapperNudgeFailed: {nudge_verdict:?}"
    );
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
fn stale_latch_pre_plan_early_return_backs_off_instead_of_requeueing() {
    let mut results = Vec::new();

    {
        let (_dir, project, store, mut config, snapshot) = batch_fixture(1);
        let runtime = store.runtime_paths();
        config.agents.hibernate.unload_after = "off".into();
        admit(true, false).publish(runtime).unwrap();

        let pass1 = queue_idle_batches(&snapshot, &store, &config, "build-1");
        assert_eq!(pass1.len(), 1);
        run_batch(
            &store,
            &project,
            &pass1[0].1,
            &config,
            || Ok(snapshot.clone()),
            |_| {},
            no_scope,
        );

        let pass2 = queue_idle_batches(&snapshot, &store, &config, "build-2");
        assert_eq!(pass2.len(), 1);
        run_batch(
            &store,
            &project,
            &pass2[0].1,
            &config,
            refresh_err,
            |_| {},
            no_scope,
        );

        let verdict = read_verdicts(runtime)
            .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
            .and_then(|record| record.swap.clone());
        let is_transient = matches!(
            verdict,
            Some(StageVerdict {
                assisted_reason: Some(ref assisted),
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if assisted == "NoScope"
        );
        let pass3 = queue_idle_batches(&snapshot, &store, &config, "build-2");
        results.push(("structural_swap", is_transient, pass3.is_empty()));
    }

    {
        let (_dir, project, store, mut config, snapshot) = batch_fixture(1);
        let runtime = store.runtime_paths();
        config.agents.hibernate.unload_after = "1m".into();
        admit(false, true).publish(runtime).unwrap();

        let prior_recorded = rested_at(&snapshot.agents[0]) - std::time::Duration::from_secs(60);
        let preflight_reason = Hold::ResumePreflight {
            reason: "profile changed".into(),
        }
        .reason();
        execute::record_verdict_slot(
            runtime,
            &snapshot.agents[0].kind,
            &snapshot.agents[0].agent_id,
            StageSlot::Unload,
            &preflight_reason,
            execute::VerdictInput::RestScoped,
            prior_recorded,
        );

        let pass1 = queue_idle_batches(&snapshot, &store, &config, "build-1");
        assert_eq!(pass1.len(), 1);
        assert_eq!(pass1[0].1.requests[0].stage, BatchStage::Unload);
        run_batch(
            &store,
            &project,
            &pass1[0].1,
            &config,
            refresh_err,
            |_| {},
            no_scope,
        );

        let verdict = read_verdicts(runtime)
            .get(&snapshot.agents[0].kind, &snapshot.agents[0].agent_id)
            .and_then(|record| record.unload.clone());
        let is_transient = matches!(
            verdict,
            Some(StageVerdict {
                assisted_reason: Some(ref assisted),
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if assisted == &preflight_reason
        );
        let pass2 = queue_idle_batches(&snapshot, &store, &config, "build-1");
        results.push(("rest_scoped_unload", is_transient, pass2.is_empty()));
    }

    assert_eq!(
        results,
        vec![
            ("structural_swap", true, true),
            ("rest_scoped_unload", true, true),
        ]
    );
}

#[test]
fn matching_or_fresher_latch_landing_before_pre_plan_early_return_stays_unchanged() {
    let (_dir, project, store, mut config, snapshot) = batch_fixture(1);
    let runtime = store.runtime_paths();
    config.agents.hibernate.unload_after = "off".into();
    admit(true, false).publish(runtime).unwrap();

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
        no_scope,
    );
    let before_bytes = std::fs::read(verdicts_path(runtime)).unwrap();

    run_batch(
        &store,
        &project,
        raced_batch,
        &config,
        refresh_err,
        |_| {},
        no_scope,
    );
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
        no_scope,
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
        no_scope,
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
            "stage": "freeze"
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
        no_scope,
    );
    assert_eq!(
        std::fs::read(verdicts_path(runtime)).unwrap(),
        after_upgrade_bytes,
        "legacy request lacking planned_past must preserve standing latch on refresh Err"
    );
}

#[test]
fn pid_changed_pre_plan_return_keeps_live_latch_and_backs_off_stale_latch() {
    let (_dir, project, store, mut config, snapshot_s1) = batch_fixture(1);
    let runtime = store.runtime_paths();
    config.agents.hibernate.unload_after = "off".into();
    admit(true, false).publish(runtime).unwrap();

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
        no_scope,
    );
    let latch_recorded_at = read_verdicts(runtime)
        .get(&snapshot_s2.agents[0].kind, &snapshot_s2.agents[0].agent_id)
        .and_then(|record| record.swap.as_ref())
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
        no_scope,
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
        no_scope,
    );
    let verdict = read_verdicts(runtime)
        .get(&snapshot_s2.agents[0].kind, &snapshot_s2.agents[0].agent_id)
        .and_then(|record| record.swap.clone());
    assert!(
        matches!(
            verdict,
            Some(StageVerdict {
                assisted_reason: Some(ref assisted),
                class: VerdictClass::Transient { attempts: 1, .. },
                ..
            }) if assisted == "NoScope"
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
    let (_dir, store, base_agent, _config, _scope) = decision_fixture();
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

    let stale_marker = UnloadWakePending {
        kind: agent_stale.kind.clone(),
        agent_id: agent_stale.agent_id.clone(),
        pane_id: pane_stale.clone(),
        requested_at: now - UNLOAD_WAKE_HOLD_LIMIT - std::time::Duration::from_secs(60),
        stamped_at: None,
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    let active_marker = UnloadWakePending {
        kind: agent_active.kind.clone(),
        agent_id: agent_active.agent_id.clone(),
        pane_id: pane_active.clone(),
        requested_at: now,
        stamped_at: None,
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    let stale_path = unload_wake_pending_path(runtime, &pane_stale);
    let active_path = unload_wake_pending_path(runtime, &pane_active);
    crate::disk::atomic::write_temp_then_rename_cache(&stale_path, &stale_marker).unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(&active_path, &active_marker).unwrap();

    let mut snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        store.paths().workspace_id.clone(),
        vec![agent_stale.clone(), agent_active.clone()],
        now,
    );
    project_hibernation(&mut snapshot, store.paths(), runtime);

    assert!(!snapshot.agents[0].unload_transition);
    assert!(snapshot.agents[1].unload_transition);
    assert!(
        stale_path.exists(),
        "project_hibernation must leave stale wake marker in place"
    );
    assert!(active_path.exists());
    assert!(active_unload_wake_pending(runtime, &pane_stale, Some(&agent_stale), now).is_none());
    assert!(
        stale_path.exists(),
        "active_unload_wake_pending must leave stale wake marker in place"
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
fn prune_stale_unload_wake_pending_pairs_by_pane_not_session_id() {
    let (_dir, store, base_agent, _config, _scope) = decision_fixture();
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

    let active_marker = UnloadWakePending {
        kind: live_same_session.kind.clone(),
        agent_id: live_same_session.agent_id.clone(),
        pane_id: pane_active.clone(),
        requested_at: stamped_at,
        stamped_at: Some(stamped_at),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    let stale_replaced_marker = UnloadWakePending {
        kind: replacement_occupant.kind.clone(),
        agent_id: "sess-old".into(),
        pane_id: pane_replaced.clone(),
        requested_at: stamped_at,
        stamped_at: Some(stamped_at),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    let active_path = unload_wake_pending_path(runtime, &pane_active);
    let replaced_path = unload_wake_pending_path(runtime, &pane_replaced);
    crate::disk::atomic::write_temp_then_rename_cache(&active_path, &active_marker).unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(&replaced_path, &stale_replaced_marker)
        .unwrap();

    assert!(
        active_unload_wake_pending(runtime, &pane_active, Some(&live_same_session), now).is_some()
    );
    assert!(
        active_unload_wake_pending(runtime, &pane_replaced, Some(&replacement_occupant), now)
            .is_none()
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
fn prune_stale_unload_wake_pending_resolves_agent_panes_without_agent_pane_stamp() {
    let (_dir, store, base_agent, _config, _scope) = decision_fixture();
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

    let resumed_marker = UnloadWakePending {
        kind: resumed_via_agent_panes.kind.clone(),
        agent_id: resumed_via_agent_panes.agent_id.clone(),
        pane_id: pane_resumed.clone(),
        requested_at: stamped_at,
        stamped_at: Some(stamped_at),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    let rebound_marker = UnloadWakePending {
        kind: live_via_agent_panes.kind.clone(),
        agent_id: live_via_agent_panes.agent_id.clone(),
        pane_id: pane_rebound.clone(),
        requested_at: stamped_at,
        stamped_at: Some(stamped_at),
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    let resumed_path = unload_wake_pending_path(runtime, &pane_resumed);
    let rebound_path = unload_wake_pending_path(runtime, &pane_rebound);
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
    let stale_race_marker = UnloadWakePending {
        kind: live_via_agent_panes.kind.clone(),
        agent_id: live_via_agent_panes.agent_id.clone(),
        pane_id: pane_race.clone(),
        requested_at: now - UNLOAD_WAKE_HOLD_LIMIT - std::time::Duration::from_secs(60),
        stamped_at: None,
        wrapper_pid: Some(std::process::id()),
        wrapper_start: crate::proc::process_start_token(std::process::id()),
    };
    let fresh_race_marker = UnloadWakePending {
        requested_at: now,
        ..stale_race_marker.clone()
    };
    let race_path = unload_wake_pending_path(runtime, &pane_race);
    crate::disk::atomic::write_temp_then_rename_cache(&race_path, &stale_race_marker).unwrap();

    prune_stale_unload_wake_pending_with(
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
        read_unload_wake_pending(runtime, &pane_race),
        Some(fresh_race_marker),
        "republished marker must not be unlinked by a concurrent stale-marker prune"
    );
}

#[test]
fn recorded_request_holds_hibernation_while_pings_and_esc_still_freeze() {
    use crate::agents::{AgentContext, AgentStatus, TurnSettle, TurnSettleOutcome};

    let ts = |secs: i64| jiff::Timestamp::from_second(secs).unwrap();

    for status in [AgentStatus::Success, AgentStatus::Idle] {
        let (_dir, store, mut agent, policy, scope) = decision_fixture();
        agent.status = status;
        agent.last_activity = ts(1_000);
        agent.turn_ended_at = Some(ts(1_000));
        agent.context = Some(AgentContext {
            recorded_request_at: Some(ts(1_050)),
            ..Default::default()
        });
        assert_eq!(
            decision(&store, &agent, &policy, &scope, 1_500),
            Verdict::Hold(Hold::Busy),
            "{status:?} with newer recorded request"
        );
        agent.context.as_mut().unwrap().recorded_request_at = None;
        assert_eq!(
            decision(&store, &agent, &policy, &scope, 1_500),
            Verdict::Hibernate { idle_secs: 500 },
            "{status:?} without recorded request"
        );
    }

    let (_dir, store, mut closed_ping, policy, scope) = decision_fixture();
    closed_ping.status = AgentStatus::Success;
    closed_ping.ping_opened_at = Some(ts(1_040));
    closed_ping.pinged_at = Some(ts(1_060));
    closed_ping.context = Some(AgentContext {
        recorded_request_at: Some(ts(1_050)),
        ..Default::default()
    });
    assert_eq!(
        decision(&store, &closed_ping, &policy, &scope, 1_500),
        Verdict::Hibernate { idle_secs: 500 }
    );

    let mut open_ping = closed_ping.clone();
    open_ping.ping_turn = true;
    open_ping.pinged_at = Some(ts(1_030));
    assert_eq!(
        decision(&store, &open_ping, &policy, &scope, 1_500),
        Verdict::Hibernate { idle_secs: 500 }
    );

    let mut lost_ping_close = closed_ping;
    lost_ping_close.ping_turn = true;
    lost_ping_close.pinged_at = None;
    assert_eq!(
        decision(&store, &lost_ping_close, &policy, &scope, 1_500),
        Verdict::Hibernate { idle_secs: 500 }
    );

    for status in [AgentStatus::Idle, AgentStatus::Success] {
        for dropped in [false, true] {
            let (_dir, store, mut agent, policy, scope) = decision_fixture();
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
                decision(&store, &agent, &policy, &scope, 1_379),
                Verdict::Hold(Hold::Clock),
                "{status:?} dropped={dropped}"
            );
            assert_eq!(
                decision(&store, &agent, &policy, &scope, 1_380),
                Verdict::Hibernate { idle_secs: 180 },
                "{status:?} dropped={dropped}"
            );
        }
    }
}
