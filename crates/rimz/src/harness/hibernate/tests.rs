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
        let blocker = crate::blocker::Blocker::from(config.schedule().unwrap_err());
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
        let mut requests = Vec::new();
        hibernate_idle_agents_with(
            snapshot,
            paths,
            runtime,
            &config,
            &SeatPolicy::default(),
            |request| {
                requests.push(request.clone());
                true
            },
            |_| {},
        );
        requests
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
    assert!(!verdict_record_path(runtime, &agent.kind, &agent.agent_id).exists());
    snapshot.now = jiff::Timestamp::from_second(1_184).unwrap();
    assert!(spawned(&snapshot).is_empty());
    assert!(!verdict_record_path(runtime, &agent.kind, &agent.agent_id).exists());
    snapshot.now = jiff::Timestamp::from_second(1_185).unwrap();
    assert_eq!(spawned(&snapshot).len(), 1);
    crate::disk::atomic::write_temp_then_rename_cache(
        &wake_stamp_path(runtime, Some(&pane)),
        &serde_json::json!({"focus": "1970-01-01T00:19:50Z"}),
    )
    .unwrap();
    snapshot.now = jiff::Timestamp::from_second(1_199).unwrap();
    assert!(spawned(&snapshot).is_empty());
    assert_eq!(
        read_verdict_record(&verdict_record_path(runtime, &agent.kind, &agent.agent_id))
            .fired_at
            .unwrap()
            .as_second(),
        1_185
    );
    snapshot.now = jiff::Timestamp::from_second(1_200).unwrap();
    assert_eq!(
        spawned(&snapshot).len(),
        1,
        "a fire before a focus wake must not extend its grace"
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
    let requests = spawned(&snapshot);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].pane_id, pane);
    assert_eq!(requests[0].root_pid, 42);
    assert_eq!(requests[0].idle_secs, 240);
    assert!(spawned(&snapshot).is_empty());
    snapshot.now = jiff::Timestamp::from_second(1_270).unwrap();
    assert_eq!(spawned(&snapshot).len(), 1);
    assert!(crate::store::hibernate::read(paths).is_empty());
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
    snapshot.now = jiff::Timestamp::from_second(3069).unwrap();
    assert!(spawned(&snapshot).is_empty());
    snapshot.now = jiff::Timestamp::from_second(3070).unwrap();
    assert_eq!(
        spawned(&snapshot).len(),
        1,
        "recorded agents deepen even with a sleeping status"
    );
    assert!(
        spawned(&snapshot).is_empty(),
        "deepening shares spawn pacing"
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
            runtime,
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
            runtime,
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
            runtime,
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
            runtime,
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
            runtime,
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
            runtime,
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
            runtime,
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
            runtime,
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
            runtime,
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
                runtime,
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
                runtime,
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
                runtime,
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
            runtime,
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
            runtime,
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
        let mut requests = Vec::new();
        hibernate_idle_agents_with(
            snap,
            paths,
            runtime,
            cfg,
            &SeatPolicy::default(),
            |request| {
                requests.push(request.clone());
                true
            },
            |_| {},
        );
        requests
    };
    let mut disabled = config.clone();
    disabled.agents.hibernate.enabled = Some(false);
    assert!(spawned(&snapshot, &disabled).is_empty());
    assert_eq!(spawned(&snapshot, &config).len(), 1);
    assert!(
        spawned(&snapshot, &config).is_empty(),
        "automatic unload shares spawn pacing"
    );
}

#[cfg(unix)]
#[test]
fn automatic_unload_via_run_request_enforces_unload_after_and_appends_assist() {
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
        workspace_id: id.clone(),
        kind: AgentKind::new_unchecked("claude"),
        agent_id: "native-auto-unload".into(),
        pane_id: pane.clone(),
        label: "@coder".into(),
        root_pid: std::process::id(),
        idle_secs: 7 * 3600,
    };

    let mut config = MachineConfig::default();
    config.agents.hibernate.after = "1m".into();
    config.agents.hibernate.deep_after = "2m".into();
    config.agents.hibernate.unload_after = "6h".into();

    // Too recent for unload_after (even though past `after`): does not unload or append assist.
    let recent_agent = make_agent(rested_recent);
    let recent_snap = make_snapshot(&recent_agent);
    let mut assists = Vec::new();
    execute::run_request_with(
        &store,
        Some(&project),
        &recent_snap,
        &request,
        &config,
        None,
        || Ok(recent_snap.clone()),
        |record| assists.push(record),
    )
    .unwrap();
    assert!(assists.is_empty());
    assert!(crate::store::hibernate::read(&paths).is_empty());
    assert!(matches!(
        read_verdict_record(&verdict_record_path(
            &runtime,
            &request.kind,
            &request.agent_id
        ))
        .unload,
        Some(StageVerdict {
            class: VerdictClass::Transient { .. },
            ..
        })
    ));
    let _ = std::fs::remove_file(verdict_record_path(
        &runtime,
        &request.kind,
        &request.agent_id,
    ));

    let mut off_cfg = config.clone();
    off_cfg.agents.hibernate.unload_after = "off".into();
    let due_agent = make_agent(rested_long);
    let due_snap = make_snapshot(&due_agent);
    execute::run_request_with(
        &store,
        Some(&project),
        &due_snap,
        &request,
        &off_cfg,
        None,
        || Ok(due_snap.clone()),
        |record| assists.push(record),
    )
    .unwrap();
    assert!(assists.is_empty());
    assert!(crate::store::hibernate::read(&paths).is_empty());
    let _ = std::fs::remove_file(verdict_record_path(
        &runtime,
        &request.kind,
        &request.agent_id,
    ));

    // Seed a prior swap entry with 4096 bytes reclaimed so we verify delta reporting on transition.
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

    execute::run_request_with(
        &store,
        Some(&project),
        &due_snap,
        &request,
        &config,
        None,
        || Ok(due_snap.clone()),
        |record| assists.push(record),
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
    let request = HibernateHelperRequest {
        workspace_id: id.clone(),
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        pane_id: pane.clone(),
        label: "@coder".into(),
        root_pid: std::process::id(),
        idle_secs: 7 * 3600,
    };
    let mut config = MachineConfig::default();
    config.agents.hibernate.after = "1m".into();
    config.agents.hibernate.deep_after = "2m".into();
    config.agents.hibernate.unload_after = "6h".into();

    let mut assists = Vec::new();
    execute::run_request_with(
        &store,
        Some(&project),
        &snapshot,
        &request,
        &config,
        None,
        || Ok(snapshot.clone()),
        |record| assists.push(record),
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
            &runtime,
            &identity,
            at,
        )
    };
    let verdict = read_verdict_record(&verdict_record_path(&runtime, &agent.kind, &agent.agent_id));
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
        let request = HibernateHelperRequest {
            workspace_id: id,
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: pane.clone(),
            label: "@step".into(),
            root_pid: std::process::id(),
            idle_secs: 7 * 3600,
        };
        let mut config = MachineConfig::default();
        config.agents.hibernate.after = "1m".into();
        config.agents.hibernate.deep_after = "2m".into();
        config.agents.hibernate.unload_after = "6h".into();

        let probe_scope = scope.clone();
        let mut assists = Vec::new();
        execute::run_request_with_swap(
            &store,
            Some(&project),
            &snapshot,
            &request,
            &config,
            None,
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
        let verdict =
            read_verdict_record(&verdict_record_path(&runtime, &agent.kind, &agent.agent_id));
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
            &runtime,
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
    assert_eq!(turn_verdict.swap, None);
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
    assert_eq!(
        crate::trust::grant(&project)
            .expect("grant trust on room project root")
            .state,
        crate::trust::TrustState::Trusted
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
    // Deliberately leave snapshot.project_root absent so run_request_with must
    // resolve the room's project root from the workspace record, never from
    // agent.worktree_path (which is a linked worktree and reads as untrusted).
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

    let request = HibernateHelperRequest {
        workspace_id: id.clone(),
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        pane_id: pane.clone(),
        label: "@warm".into(),
        root_pid: std::process::id(),
        idle_secs: 600,
    };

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
    execute::run_request_with(
        &store,
        None,
        &snap,
        &request,
        &config,
        None,
        || Ok(snap.clone()),
        |record| assists.push(record),
    )
    .unwrap();
    responder.join().unwrap();

    assert!(
        crate::store::hibernate::read(&paths).is_empty(),
        "trusted room project root's keep-warm policy must hold automatic unload for a linked-worktree agent"
    );
    assert!(assists.is_empty());

    // Without any workspace record (no room root), run_request_with refuses rather
    // than falling back to agent.worktree_path or an empty path.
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
        execute::run_request_with(
            &store,
            None,
            &no_warm_snap,
            &request,
            &config,
            None,
            || Ok(no_warm_snap.clone()),
            |record| assists.push(record),
        )
        .unwrap();
        responder2.join().unwrap();
    } else {
        execute::run_request_with(
            &store,
            None,
            &no_warm_snap,
            &request,
            &config,
            None,
            || Ok(no_warm_snap.clone()),
            |record| assists.push(record),
        )
        .unwrap();
    }
    assert!(
        crate::store::hibernate::read(&paths).is_empty(),
        "run_request_with must refuse when no room project root is available"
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
        StageVerdict {
            reason: "NoScope".into(),
            recorded_at: t(1_800),
            class: VerdictClass::Structural {
                identity: base_id.clone(),
            },
        },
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
            runtime,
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
            runtime,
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
            runtime,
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
            runtime,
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
        StageVerdict {
            reason: Hold::SupervisedRun.reason(),
            recorded_at: t(21_600),
            class: VerdictClass::RestScoped,
        },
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
            runtime,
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
            runtime,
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
        execute::record_transient_verdict(
            runtime,
            &agent.kind,
            &agent.agent_id,
            StageSlot::Swap,
            "ForeignProcess",
            Some(rested_at(&agent)),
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
            runtime,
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
            runtime,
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
            runtime,
            &base_id,
            after_rest,
        ),
        Some(ProducerAction::Swap(SwapAction::Freeze)),
        "new rest voids transient verdict"
    );
    execute::record_transient_verdict(
        runtime,
        &reset_agent.kind,
        &reset_agent.agent_id,
        StageSlot::Swap,
        "ForeignProcess",
        Some(rested_at(&reset_agent)),
        after_rest,
    );
    let record = read_verdict_record(&verdict_record_path(
        runtime,
        &reset_agent.kind,
        &reset_agent.agent_id,
    ));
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
    Admission {
        available: true,
        reason: None,
        unload_available: false,
        unload_reason: Some("off".into()),
    }
    .publish(&runtime)
    .unwrap();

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
        workspace_id: id.clone(),
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        pane_id: pane.clone(),
        label: "@worker".into(),
        root_pid: 42,
        idle_secs: 3_600,
    };
    let clear = || {
        let _ = std::fs::remove_file(verdict_record_path(&runtime, &agent.kind, &agent.agent_id));
    };

    let uid = nix::unistd::Uid::current().as_raw();
    let scope = ScopePath::from_cgroup(
        dir.path(),
        &format!(
            "0::/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/{}verdict.scope",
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

    let mut summary = Vec::new();

    clear();
    let missing_snap = make_snap(vec![], None);
    let mut assists = Vec::new();
    execute::run_request_with_swap(
        &store,
        Some(&project),
        &missing_snap,
        &request,
        &config,
        None,
        || Ok(missing_snap.clone()),
        |r| assists.push(r),
        |_, _, _, _| unreachable!(),
        |_, _| unreachable!(),
    )
    .unwrap();
    let v = read_verdict_record(&verdict_record_path(&runtime, &agent.kind, &agent.agent_id));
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
    execute::run_request_with_swap(
        &store,
        Some(&project),
        &mismatch_snap,
        &request,
        &config,
        None,
        || Ok(mismatch_snap.clone()),
        |r| assists.push(r),
        |_, _, _, _| unreachable!(),
        |_, _| unreachable!(),
    )
    .unwrap();
    let v = read_verdict_record(&verdict_record_path(&runtime, &agent.kind, &agent.agent_id));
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
    execute::run_request_with_swap(
        &store,
        Some(&project),
        &snap,
        &request,
        &config,
        None,
        || Ok(snap.clone()),
        |r| assists.push(r),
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
    let v = read_verdict_record(&verdict_record_path(&runtime, &agent.kind, &agent.agent_id));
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
    execute::run_request_with_swap(
        &store,
        Some(&project),
        &snap,
        &request,
        &config,
        None,
        || Ok(snap.clone()),
        |r| assists.push(r),
        |_, _, _, focused| ScopeView {
            scope: Some(scope.clone()),
            provider_pid: 42,
            members: vec![42, 99],
            parents: [(42, ("claude".into(), 1)), (99, ("stray".into(), 1))].into(),
            focused,
        },
        |_, _| unreachable!(),
    )
    .unwrap();
    let v = read_verdict_record(&verdict_record_path(&runtime, &agent.kind, &agent.agent_id));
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
    execute::run_request_with_swap(
        &store,
        Some(&project),
        &snap,
        &request,
        &config,
        None,
        || Ok(focused_snap.clone()),
        |r| assists.push(r),
        |_, _, _, focused| ScopeView {
            scope: Some(scope.clone()),
            provider_pid: 42,
            members: vec![42],
            parents: [(42, ("claude".into(), 1))].into(),
            focused,
        },
        |_, _| unreachable!(),
    )
    .unwrap();
    let v = read_verdict_record(&verdict_record_path(&runtime, &agent.kind, &agent.agent_id));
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
    let err = execute::run_request_with_swap(
        &store,
        Some(&project),
        &snap,
        &request,
        &config,
        None,
        || Ok(snap.clone()),
        |r| assists.push(r),
        |_, _, _, focused| ScopeView {
            scope: Some(scope.clone()),
            provider_pid: 42,
            members: vec![42],
            parents: [(42, ("claude".into(), 1))].into(),
            focused,
        },
        |_, _| Err(CgroupErr::FreezeTimeout),
    );
    assert!(err.is_err());
    let v = read_verdict_record(&verdict_record_path(&runtime, &agent.kind, &agent.agent_id));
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
    let err = execute::run_request_with_swap(
        &store,
        Some(&project),
        &snap,
        &request,
        &config,
        None,
        || Ok(snap.clone()),
        |r| assists.push(r),
        |_, _, _, _| unreachable!(),
        |_, _| {
            Ok(ReclaimReport {
                before: 100,
                after: 50,
            })
        },
    );
    assert!(err.is_err());
    let v = read_verdict_record(&verdict_record_path(&runtime, &agent.kind, &agent.agent_id));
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
    execute::run_request_with_swap(
        &store,
        Some(&project),
        &snap,
        &request,
        &config,
        None,
        || Ok(snap.clone()),
        |r| assists.push(r),
        |_, _, _, _| unreachable!(),
        |_, _| unreachable!(),
    )
    .unwrap();
    let v = read_verdict_record(&verdict_record_path(&runtime, &agent.kind, &agent.agent_id));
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
        ]
    );
}
