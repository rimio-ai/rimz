use super::*;
use crate::RuntimePaths;
use crate::ids::MuxName;
use crate::launcher::test_backend as fake_backend;
use crate::store::run::RunStatus;

struct Fixture {
    _dir: tempfile::TempDir,
    fresh: FreshLaunch,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("launch")
            .tempdir_in("/tmp")
            .unwrap();
        let workspace_id = crate::WorkspaceId::from_project_root(dir.path());
        let store = crate::Store::open(
            crate::StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap(),
            RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        )
        .unwrap();
        let workspace = crate::ResolvedWorkspace {
            workspace_id,
            project_root: dir.path().to_owned(),
            cwd_project_root: None,
            root_class: crate::workspace::RootClass::Directory,
            worktree_root: dir.path().to_owned(),
            worktree_branch: None,
            session_name: "room".into(),
            mux_hint: Some(MuxName::Tmux),
        };
        let machine = Arc::new(crate::config::MachineConfig::default());
        let room = RoomContext::from_resolved(
            &workspace,
            machine.clone(),
            MuxName::Tmux,
            crate::room::RoomSizing::OrdinaryTab,
        )
        .unwrap();
        let launch = crate::worktree::resolve_launch_checkout(
            &workspace,
            &machine.agents.worktree,
            None,
            None,
            crate::worktree::LaunchBase::Configured,
        )
        .unwrap();
        let layout = crate::harness::spec::parse_layout_spec(
            "claude",
            &Default::default(),
            &Default::default(),
        )
        .unwrap();
        Self {
            _dir: dir,
            fresh: FreshLaunch {
                loop_fire: None,
                call: None,
                context: LaunchContext {
                    workspace,
                    store,
                    machine,
                    mux: Some(MuxName::Tmux),
                    root: None,
                    channel: None,
                },
                layout,
                launch,
                checkout: None,
                name: Some("lead".into()),
                generated_name: None,
                team: None,
                lane: crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo"),
                logins: vec!["default".parse().unwrap()],
                managed_launches: vec![crate::agents::ManagedLaunchState::Unsupported],
                ancestry: Some(LaunchAncestry::Peer {
                    launch_generation: 1,
                    launched_by: Some(crate::agents::LaunchedBy {
                        kind: crate::ids::AgentKind::new_unchecked("claude"),
                        agent_id: "caller".into(),
                    }),
                }),
                focus: LaunchFocus::Keep,
                prompt: Some("work".into()),
                prompt_index: Some(0),
                leader_index: Some(0),
                placement: Placement::NewTab,
                pick_session: false,
                reminder_section: None,
                loop_task: None,
                loop_booked_by: Vec::new(),
                loop_on: None,
                description: None,
                report: None,
                report_to: ReportTo::Launcher,
                cleanup_worktree: false,
                force_new_tab: true,
                agent_shell_persistence: crate::harness::launch::AgentShellPersistence::Room,
                room: Some(Arc::new(room)),
                recovery: crate::room::AttendedRecovery::RequireExplicitReset,
                entry: RoomEntry::Birth,
                soft_name: false,
                throttle_turn: None,
                launch_reservations: None,
                fallback_assist: None,
                history: None,
                accepted_seat: None,
                named_worktree_lane: false,
                fill: None,
            },
        }
    }

    fn leader(&self) -> LeaderRun {
        LeaderRun {
            resume: None,
            lifecycle: crate::store::run::RunLifecycle::Turn,
            keep: false,
            report_to: ReportTo::Launcher,
            timeout: None,
            retry_of: None,
            cleanup: false,
            subagent: false,
            warn: vec![],
            grace: None,
            loop_task: None,
            loop_fire: None,
            loop_booked_by: Vec::new(),
            loop_on: None,
            workflow_step: None,
            reminder_section: None,
            reader: None,
            response_receipt: false,
            launched_at: None,
            completion: RunCompletion::Watched {
                cancellation: RunCancellation::new(),
                install_interrupts: |_| Ok(()),
                termination: None,
            },
        }
    }
}

#[test]
fn resumed_workflow_leader_keeps_supervision_and_companions_start_fresh() {
    let mut fixture = Fixture::new();
    fixture.fresh.layout = crate::harness::spec::parse_layout_spec(
        "claude,claude",
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    fixture.fresh.logins.push("default".parse().unwrap());
    fixture
        .fresh
        .managed_launches
        .push(crate::agents::ManagedLaunchState::Unsupported);
    fixture.fresh.reminder_section = Some(crate::harness::launch::ReminderSection::Loop(
        "The check pulls this step forward".into(),
    ));
    let mut leader = fixture.leader();
    leader.resume = Some("saved-conversation".into());
    leader.cleanup = true;
    leader.loop_on = Some(crate::config::CheckOn::Fail);
    leader.loop_booked_by = vec![crate::agents::LaunchedBy {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        agent_id: "booker".into(),
    }];
    leader.completion = RunCompletion::Detached;
    let backend = fake_backend::Backend::default();
    let LaunchOutcome::Opened(opened) = open_fresh(
        fixture.fresh.clone(),
        Some(leader.clone()),
        &mut Unattended,
        &backend,
    )
    .unwrap() else {
        panic!("launch did not open")
    };
    let run = opened.run.unwrap();
    assert!(
        run.record.self_cleanup,
        "a self-cleaning leader's run says so"
    );
    let tabs = backend.tabs.lock().unwrap();
    let panes: Vec<_> = tabs[0]
        .panes
        .columns
        .iter()
        .flat_map(|column| &column.panes)
        .collect();
    let requests: Vec<_> = panes
        .iter()
        .map(|pane| {
            let payload = std::fs::read_to_string(pane.argv.last().unwrap()).unwrap();
            crate::harness::launch::decode_exec_request("claude", None, &payload).unwrap()
        })
        .collect();
    assert!(
        matches!(&requests[0].action,
        crate::harness::launch::ExecAction::Resume { session_id, .. } if session_id == "saved-conversation"),
        "{:?}",
        requests[0].action
    );
    assert!(
        requests[0].identity.row_key.is_some(),
        "a resumed fresh leader carries its fresh provisional key as row_key"
    );
    assert_eq!(
        requests[0].identity.row_key, requests[0].identity.launch_id,
        "a resumed fresh leader binds its own fresh provisional reservation"
    );
    assert_eq!(requests[0].run_id, Some(run.record.run_id));
    assert_eq!(requests[0].reminder_section, fixture.fresh.reminder_section);
    assert!(requests[0].close_pane_on_exit && requests[0].exit_on_run_completion);
    assert!(matches!(
        requests[1].action,
        crate::harness::launch::ExecAction::Launch { .. }
    ));
    assert_eq!(requests[1].identity.row_key, None);
    assert!(requests[1].run_id.is_none());
    assert!(
        requests
            .iter()
            .all(|request| request.identity.params.login.is_none())
    );
    assert!(
        requests
            .iter()
            .all(
                |request| request.identity.params.loop_booked_by == leader.loop_booked_by
                    && request.identity.params.loop_on == leader.loop_on
            ),
        "every cell of a fired launch carries the booking chain"
    );
}

/// A fire's blocking launch is the task's agent: its row carries the task (`launched_by` joins
/// on it) and its run the fire's id. A workflow step's leader outside any loop task still
/// carries none.
/// A fresh agy leader whose limiting `mcps` list has no prompt to ride: the
/// production entry refuses it at layout, before any pane opens.
#[test]
fn a_fresh_antigravity_leader_with_a_limiting_mcps_list_and_no_prompt_is_refused() {
    let mut fixture = Fixture::new();
    fixture.fresh.layout = antigravity_with_limiting_mcps();
    let backend = fake_backend::Backend::default();
    let Err(error) = open_fresh(
        fixture.fresh.clone(),
        Some(fixture.leader()),
        &mut Unattended,
        &backend,
    ) else {
        panic!("a fresh limiting list with no prompt opened");
    };
    assert!(
        error.chain().any(|cause| matches!(
            cause.downcast_ref::<crate::harness::plan::LaunchFinalizeError>(),
            Some(
                crate::harness::plan::LaunchFinalizeError::ListNeedsAgentFile { field: "mcps", .. }
            )
        )),
        "{error:#}"
    );
    assert!(backend.tabs.lock().unwrap().is_empty());
}

/// A workflow step that resumes its agy leader keeps the servers its
/// conversation started with, so the same list is never refused there.
#[test]
fn a_resumed_antigravity_leader_with_a_limiting_mcps_list_opens() {
    let mut fixture = Fixture::new();
    fixture.fresh.layout = antigravity_with_limiting_mcps();
    let mut leader = fixture.leader();
    leader.resume = Some("saved-conversation".into());
    let backend = fake_backend::Backend::default();
    let outcome = open_fresh(
        fixture.fresh.clone(),
        Some(leader),
        &mut Unattended,
        &backend,
    );
    assert!(
        matches!(outcome, Ok(LaunchOutcome::Opened(_))),
        "{:#}",
        outcome.err().unwrap()
    );
}

fn antigravity_with_limiting_mcps() -> crate::harness::spec::LayoutSpec {
    let mut layout = crate::harness::spec::parse_layout_spec(
        "antigravity",
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    let crate::harness::spec::Cell::Agent(cell) = &mut layout.columns[0].rows[0] else {
        panic!("an agent cell")
    };
    cell.mcps = Some(vec!["github".parse().unwrap()]);
    layout
}

#[test]
fn a_fires_blocking_launch_carries_its_task_and_fire_and_a_taskless_step_none() {
    let request_of = |leader: LeaderRun| {
        let fixture = Fixture::new();
        let backend = fake_backend::Backend::default();
        let LaunchOutcome::Opened(opened) =
            open_fresh(fixture.fresh, Some(leader), &mut Unattended, &backend).unwrap()
        else {
            panic!("launch did not open")
        };
        let tabs = backend.tabs.lock().unwrap();
        let pane = &tabs[0].panes.columns[0].panes[0];
        let payload = std::fs::read_to_string(pane.argv.last().unwrap()).unwrap();
        let request =
            crate::harness::launch::decode_exec_request("claude", None, &payload).unwrap();
        (request, opened.run.unwrap().record)
    };
    let fire = crate::ids::FireId::new(&crate::ids::TaskId::new());
    let mut blocking = Fixture::new().leader();
    blocking.loop_task = Some("nightly".into());
    blocking.loop_fire = Some(fire.clone());
    let (request, record) = request_of(blocking);
    assert_eq!(
        request.identity.params.loop_task.as_deref(),
        Some("nightly")
    );
    assert_eq!(record.loop_task.as_deref(), Some("nightly"));
    assert_eq!(request.identity.params.loop_fire.as_ref(), Some(&fire));
    assert_eq!(record.loop_fire, Some(fire));

    let mut step = Fixture::new().leader();
    step.workflow_step = Some(crate::store::workflow_run::Pin {
        run: crate::ids::WorkflowRunId::new(),
        step: 1,
        attempt: 1,
    });
    step.completion = RunCompletion::Detached;
    let (request, record) = request_of(step);
    assert_eq!(request.identity.params.loop_task, None);
    assert_eq!(record.loop_fire, None);
}

#[test]
fn a_launch_no_fire_owns_carries_its_chain_on_every_cell_and_its_task_on_the_leader() {
    let mut fixture = Fixture::new();
    fixture.fresh.layout = crate::harness::spec::parse_layout_spec(
        "claude,claude",
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    fixture.fresh.logins.push("default".parse().unwrap());
    fixture
        .fresh
        .managed_launches
        .push(crate::agents::ManagedLaunchState::Unsupported);
    fixture.fresh.report_to = ReportTo::Nobody;
    fixture.fresh.loop_task = Some("nightly".into());
    fixture.fresh.loop_booked_by = vec![crate::agents::LaunchedBy {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        agent_id: "booker".into(),
    }];
    let backend = fake_backend::Backend::default();
    let LaunchOutcome::Opened(opened) =
        open_fresh(fixture.fresh.clone(), None, &mut Unattended, &backend).unwrap()
    else {
        panic!("launch did not open")
    };
    assert!(opened.run.is_none(), "no run of the fire owns the launch");
    let tabs = backend.tabs.lock().unwrap();
    let requests: Vec<_> = tabs[0]
        .panes
        .columns
        .iter()
        .flat_map(|column| &column.panes)
        .map(|pane| {
            let payload = std::fs::read_to_string(pane.argv.last().unwrap()).unwrap();
            crate::harness::launch::decode_exec_request("claude", None, &payload).unwrap()
        })
        .collect();
    assert_eq!(
        requests
            .iter()
            .map(|request| request.identity.params.loop_task.as_deref())
            .collect::<Vec<_>>(),
        [Some("nightly"), None]
    );
    assert!(
        requests
            .iter()
            .all(
                |request| request.identity.params.loop_booked_by == fixture.fresh.loop_booked_by
                    && request.run_id.is_none()
            ),
        "every cell carries the booking chain"
    );
}

#[test]
fn committed_launch_counts_once_even_when_run_publication_fails() {
    crate::harness::throttle::tests::assert_committed_launch_counts_once(|turn| {
        let fixture = Fixture::new();
        let store = fixture.fresh.context.store.clone();
        let mut fresh = fixture.fresh.clone();
        fresh.throttle_turn = Some(turn);
        let mut leader = fixture.leader();
        leader.completion = RunCompletion::Watched {
            cancellation: RunCancellation::new(),
            install_interrupts: |_| anyhow::bail!("interrupt listener unavailable"),
            termination: None,
        };
        let backend = fake_backend::Backend::default();
        let result = open_fresh(fresh, Some(leader), &mut Unattended, &backend);
        assert_eq!(
            result.err().unwrap().to_string(),
            "interrupt listener unavailable"
        );
        assert!(backend.tabs.lock().unwrap().is_empty());
        store.snapshot_cached().unwrap().agents.to_vec()
    });
}

/// A session workflow leader is resident when its spec resolves, under no flags, to a team,
/// whether or not a loop task started it: a team whose seat is a `tier:` definition resolves,
/// and that definition alone is no team.
#[test]
fn a_session_leader_on_a_team_of_tiered_seats_is_resident() {
    let fixture = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("agents")).unwrap();
    for (name, fields) in [
        ("claude", ""),
        ("codex", ""),
        ("tiered", "harness: codex\ntier: principal\ntools: [Read]\n"),
    ] {
        std::fs::write(
            root.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Test\n{fields}---\nBody."),
        )
        .unwrap();
    }
    let mut machine = crate::config::MachineConfig::default();
    let loaded = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    machine.agents.profiles = loaded.agent_profiles;
    machine.agents.teams =
        toml::from_str("[forge]\nleader = 'lead'\nroles = [{role = 'lead', profile = 'tiered'}]")
            .unwrap();
    let machine = Arc::new(machine);
    let mut leader = fixture.leader();
    leader.lifecycle = crate::store::run::RunLifecycle::Session;
    leader.workflow_step = Some(crate::store::workflow_run::Pin {
        run: crate::ids::WorkflowRunId::new(),
        step: 1,
        attempt: 1,
    });
    let mut resident = Vec::new();
    for task in [None, Some("nightly")] {
        leader.loop_task = task.map(Into::into);
        resident.push(["forge", "tiered"].map(|spec| {
            let request = crate::launcher::LayoutRequest {
                context: LaunchContext {
                    machine: machine.clone(),
                    ..fixture.fresh.context.clone()
                },
                launch: crate::launcher::LayoutLaunch {
                    ask: crate::launcher::LayoutAsk::fresh(
                        crate::harness::seat::SeatRequest::for_profile(spec),
                        crate::harness::seat::LaunchKnobs::default(),
                    ),
                    ..Default::default()
                },
                cwd: None,
                allow_in_place: false,
                entry: RoomEntry::Birth,
                starter: crate::launcher::Starter::Workflow,
                automation: None,
                leader_run: None,
                workflow_scope: crate::harness::workflow_run::StepScope::Doorway,
                skip_capacity: false,
                workflow_base: None,
                prior_middleware_hold: None,
            };
            crate::launcher::resident_leader(&request, &leader)
        }));
    }
    assert_eq!(resident, [[true, false]; 2]);
}

#[test]
fn session_lifecycle_reaches_the_published_record() {
    let fixture = Fixture::new();
    let mut leader = fixture.leader();
    leader.lifecycle = crate::store::run::RunLifecycle::Session;
    let backend = fake_backend::Backend::default();
    let LaunchOutcome::Opened(opened) = open_fresh(
        fixture.fresh.clone(),
        Some(leader),
        &mut Unattended,
        &backend,
    )
    .unwrap() else {
        panic!("launch did not open");
    };
    let run = opened.run.unwrap();
    assert_eq!(
        crate::harness::run::load(run.store.paths(), &run.record.run_id)
            .unwrap()
            .lifecycle,
        crate::store::run::RunLifecycle::Session,
    );
}

#[test]
fn subagent_pane_title_names_its_parent() {
    let fixture = Fixture::new();
    let backend = fake_backend::Backend::default();
    let LaunchOutcome::Opened(parent) = open_fresh(
        fixture.fresh.clone(),
        Some(fixture.leader()),
        &mut Unattended,
        &backend,
    )
    .unwrap() else {
        panic!("parent launch did not open");
    };
    let mut child = fixture.fresh.clone();
    child.name = Some("child".into());
    child.ancestry = Some(LaunchAncestry::Subagent {
        parent_agent_id: parent.identities[0].agent_id.clone(),
        parent_agent_kind: parent.identities[0].kind.clone(),
        launch_generation: 1,
    });
    let LaunchOutcome::Opened(_) =
        open_fresh(child, Some(fixture.leader()), &mut Unattended, &backend).unwrap()
    else {
        panic!("child launch did not open");
    };
    let tabs = backend.tabs.lock().unwrap();
    assert_eq!(
        tabs[1].panes.columns[0].panes[0].name.as_deref(),
        Some("claude (@lead) › claude subagent (@child)")
    );
}

/// The exec request of the leader pane in tab `tab`.
fn tab_request(
    backend: &fake_backend::Backend,
    tab: usize,
    kind: &str,
) -> crate::harness::launch::ExecRequest {
    let tabs = backend.tabs.lock().unwrap();
    let payload =
        std::fs::read_to_string(tabs[tab].panes.columns[0].panes[0].argv.last().unwrap()).unwrap();
    crate::harness::launch::decode_exec_request(kind, None, &payload).unwrap()
}

/// Launch `@child` as a subagent of a fresh `@leader`, with its cell shaped by `shape`.
fn launch_child(
    fixture: &Fixture,
    backend: &fake_backend::Backend,
    spec: &str,
    shape: impl FnOnce(&mut crate::harness::spec::AgentCell),
) -> (RunRecord, crate::harness::launch::ExecRequest) {
    let LaunchOutcome::Opened(parent) = open_fresh(
        fixture.fresh.clone(),
        Some(fixture.leader()),
        &mut Unattended,
        backend,
    )
    .unwrap() else {
        panic!("parent launch did not open");
    };
    let mut child = fixture.fresh.clone();
    child.name = Some("child".into());
    child.layout =
        crate::harness::spec::parse_layout_spec(spec, &Default::default(), &Default::default())
            .unwrap();
    let crate::harness::spec::Cell::Agent(cell) = &mut child.layout.columns[0].rows[0] else {
        panic!("an agent layout");
    };
    shape(cell);
    child.ancestry = Some(LaunchAncestry::Subagent {
        parent_agent_id: parent.identities[0].agent_id.clone(),
        parent_agent_kind: parent.identities[0].kind.clone(),
        launch_generation: 1,
    });
    let mut leader = fixture.leader();
    leader.subagent = true;
    leader.reader = Some("lead".into());
    let LaunchOutcome::Opened(opened) =
        open_fresh(child, Some(leader), &mut Unattended, backend).unwrap()
    else {
        panic!("child launch did not open");
    };
    (opened.run.unwrap().record, tab_request(backend, 1, spec))
}

#[test]
fn a_subagent_is_told_its_result_file_in_its_launchers_unit_as_it_sees_it() {
    let fixture = Fixture::new();
    let store = fixture.fresh.context.store.clone();
    let host = store
        .paths()
        .temp_unit_dir(Some("lead"))
        .join("child.output");
    std::fs::create_dir_all(host.parent().unwrap()).unwrap();
    std::fs::write(&host, "an earlier child's result").unwrap();
    let backend = fake_backend::Backend::default();
    let (record, request) = launch_child(&fixture, &backend, "claude", |_| {});
    assert_eq!(record.result_file.as_deref(), Some(host.as_path()));
    assert!(!host.exists(), "the launch removes a stale result");
    assert_eq!(request.result_file, record.result_file);
    let agents = store.audit_rows().unwrap();
    let machine = crate::config::MachineConfig::default();
    for (isolation, seen) in [
        (crate::config::Isolation::Host, host.clone()),
        (
            crate::config::Isolation::Scoped,
            PathBuf::from("/tmp/child.output"),
        ),
    ] {
        let plan =
            crate::harness::launch_plan::compile(crate::harness::launch_plan::LaunchPlanInputs {
                request: &request,
                cwd: &fixture.fresh.launch.cwd,
                project_root: &fixture.fresh.context.workspace.project_root,
                rimz_bin: Path::new("/bin/rimz"),
                runtime: store.runtime_paths(),
                state: store.paths(),
                machine: &machine,
                effective: None,
                accounts: &machine.accounts,
                isolation,
                bwrap: Some(Path::new("/usr/bin/bwrap")),
                agents: Ok(&agents),
                ambient_env: &std::collections::BTreeMap::new(),
                agent_shell: None,
                hibernate: false,
                recorded_system_prompt_digest: None,
                host_mnt_ns: None,
                host_relay: None,
            })
            .unwrap();
        // The scoped view spells the file under /tmp only when it lies in the unit the compile
        // resolves, so the run's reader is the compile-time temp owner.
        let told = format!(
            "write your whole result to `{}` before you end your turn",
            seen.display()
        );
        assert!(
            plan.process().reminder.contains(&told),
            "{isolation:?}: {}",
            plan.process().reminder
        );
        assert!(!plan.process().reminder.contains("final response"));
    }
}

#[test]
fn a_read_only_subagent_or_one_its_launch_text_cannot_reach_keeps_its_final_reply() {
    type Shape = fn(&mut crate::harness::spec::AgentCell);
    let cases: [(&str, &str, Shape); 3] = [
        ("plan mode", "claude", |cell| {
            cell.launch.mode = Some(crate::agents::PermissionMode::Plan);
        }),
        ("no Write tool", "claude", |cell| {
            cell.tools = Some(vec!["Read".into(), "Edit".into()]);
        }),
        ("no system channel", "amp", |_| {}),
    ];
    for (case, spec, shape) in cases {
        let fixture = Fixture::new();
        let backend = fake_backend::Backend::default();
        let (record, request) = launch_child(&fixture, &backend, spec, shape);
        assert_eq!(record.result_file, None, "{case}");
        assert_eq!(request.result_file, None, "{case}");
    }
    let fixture = Fixture::new();
    let backend = fake_backend::Backend::default();
    let (record, _) = launch_child(&fixture, &backend, "claude", |cell| {
        cell.tools = Some(vec!["Read".into(), "Write".into()]);
    });
    assert!(
        record.result_file.is_some(),
        "a tool list with Write writes its result"
    );
}

#[test]
fn pending_record_and_bound_waiter_precede_an_instant_completion_at_open() {
    let fixture = Fixture::new();
    let store = fixture.fresh.context.store.clone();
    let backend = fake_backend::Backend {
        on_open: Some(Box::new(move || {
            let records = crate::harness::run::list(store.paths()).unwrap();
            assert_eq!(
                records.len(),
                1,
                "an explicit leader run must not also create a peer run"
            );
            let mut record = records.into_iter().next().unwrap();
            assert_eq!(record.status, RunStatus::Pending);
            assert!(
                crate::store::run::run_waiter_is_live(store.runtime_paths(), &record.run_id)
                    .unwrap()
            );
            record.mark_terminal(RunStatus::Completed, jiff::Timestamp::now());
            crate::harness::run::create(store.paths(), &record).unwrap();
            crate::store::run::wake_run(store.runtime_paths(), &record);
        })),
        ..Default::default()
    };
    let leader = fixture.leader();
    let LaunchOutcome::Opened(opened) = open_fresh(
        fixture.fresh.clone(),
        Some(leader),
        &mut Unattended,
        &backend,
    )
    .unwrap() else {
        panic!("launch did not open");
    };
    assert!(opened.peer.is_none());
    let mut run = opened.run.unwrap();
    let waiter = run.waiter.take().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let record = runtime
        .block_on(waiter.wait_terminal(&run.store, Some(Duration::from_secs(1)), None))
        .unwrap();
    assert_eq!(record.status, RunStatus::Completed);
    let previous = record.run_id;
    let retry = run.retry("retry work".into(), previous.clone());
    let PreparedState::Ready(fresh) = retry.state else {
        panic!("retry discarded preparation")
    };
    assert!(Arc::ptr_eq(
        fresh.room.as_ref().unwrap(),
        fixture.fresh.room.as_ref().unwrap()
    ));
    assert!(fresh.soft_name);
    assert_eq!(fresh.prompt.as_deref(), Some("retry work"));
    assert_eq!(retry.leader_run.unwrap().retry_of, Some(previous));
    let tabs = backend.tabs.lock().unwrap();
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].title, "run claude");
    assert!(!tabs[0].focus);
}

#[test]
fn waiter_bind_failure_publishes_no_run_and_opens_no_pane() {
    let fixture = Fixture::new();
    let store = &fixture.fresh.context.store;
    std::fs::remove_dir_all(&store.runtime_paths().sock_dir).unwrap();
    std::fs::write(&store.runtime_paths().sock_dir, "not a directory").unwrap();
    let backend = fake_backend::Backend::default();
    let error = match open_fresh(
        fixture.fresh.clone(),
        Some(fixture.leader()),
        &mut Unattended,
        &backend,
    ) {
        Err(error) => error,
        Ok(_) => panic!("bind unexpectedly succeeded"),
    };
    assert_eq!(error.to_string(), "binding run socket");
    assert!(crate::harness::run::list(store.paths()).unwrap().is_empty());
    assert!(backend.tabs.lock().unwrap().is_empty());
    assert!(backend.appends.lock().unwrap().is_empty());
}

#[test]
fn termination_slot_is_armed_before_the_pending_record_is_written() {
    let fixture = Fixture::new();
    let store = fixture.fresh.context.store.clone();
    let record = RunRecord::new(
        store.paths().workspace_id.clone(),
        crate::ids::AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "work".into(),
        fixture._dir.path().to_owned(),
    );
    let slot = Arc::new(Mutex::new(None));
    let completion = RunCompletion::Watched {
        cancellation: RunCancellation::new(),
        install_interrupts: |_| Ok(()),
        termination: Some(slot.clone()),
    };
    std::thread::scope(|scope| {
        let lock =
            crate::disk::lock::WorkspaceLock::acquire(&store.paths().workspace_lock).unwrap();
        let publish = scope.spawn(|| publish_run(&store, &record, &completion).unwrap());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while slot.lock().unwrap().is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "termination was not armed before the run write took the workspace lock"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(crate::harness::run::list(store.paths()).unwrap().is_empty());
        assert!(
            crate::store::run::run_waiter_is_live(store.runtime_paths(), &record.run_id).unwrap()
        );
        drop(lock);
        assert!(publish.join().unwrap().is_some());
    });
    assert_eq!(
        crate::harness::run::load(store.paths(), &record.run_id)
            .unwrap()
            .status,
        RunStatus::Pending
    );
}

#[test]
fn a_definition_timeout_reaches_the_subagent_run_record() {
    let fixture = Fixture::new();
    let mut request = crate::harness::run::SupervisedRunRequest::new(
        crate::harness::seat::SeatRequest::for_profile("worker"),
        "Read the brief.".into(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    request.subagent = true;
    let ladder = super::super::supervised::resolve_deadline_ladder(
        request.seat.timeout,
        request.warn.as_deref(),
        request.grace,
        Some(std::time::Duration::from_secs(10 * 60)),
        &crate::config::SubagentsConfig::default(),
        jiff::Timestamp::now(),
    )
    .unwrap();
    let mut leader = fixture.leader();
    leader.subagent = true;
    leader.timeout = Some(ladder.timeout);
    leader.warn = ladder.warn;
    leader.grace = Some(ladder.grace);
    let backend = fake_backend::Backend::default();
    let LaunchOutcome::Opened(opened) = open_fresh(
        fixture.fresh.clone(),
        Some(leader),
        &mut Unattended,
        &backend,
    )
    .unwrap() else {
        panic!("launch did not open");
    };
    let run = opened.run.unwrap();
    let record = crate::harness::run::load(run.store.paths(), &run.record.run_id).unwrap();
    let ten = std::time::Duration::from_secs(10 * 60);
    assert_eq!(
        (
            record.timeout,
            record.warn,
            record.grace,
            record.deadline_at
        ),
        (
            Some(ten),
            vec![std::time::Duration::from_secs(5 * 60)],
            Some(std::time::Duration::from_secs(5 * 60)),
            Some(record.started_at.checked_add(ten).unwrap()),
        )
    );
}

#[test]
fn a_subagents_timeout_is_its_runs_clock_and_any_other_its_launchs_deadline() {
    let ten = std::time::Duration::from_secs(10 * 60);
    for subagent in [true, false] {
        let fixture = Fixture::new();
        let mut fresh = fixture.fresh.clone();
        let mut leader = fixture.leader();
        leader.subagent = subagent;
        if subagent {
            leader.timeout = Some(ten);
        } else {
            fresh.call = Some(crate::harness::call::CallSpec {
                stay: crate::harness::block::Stay::TurnEnd,
                schema: None,
                timeout: Some(ten),
            });
        }
        let backend = fake_backend::Backend::default();
        let LaunchOutcome::Opened(opened) =
            open_fresh(fresh, Some(leader), &mut Unattended, &backend).unwrap()
        else {
            panic!("launch did not open");
        };
        let run = opened.run.unwrap();
        let record = crate::harness::run::load(run.store.paths(), &run.record.run_id).unwrap();
        let launch_id = record.launch_id.clone().unwrap();
        let call = crate::store::call::load(run.store.paths(), &launch_id).unwrap();
        if subagent {
            assert_eq!(
                (record.timeout, record.deadline_at),
                (Some(ten), Some(record.started_at.checked_add(ten).unwrap()))
            );
            assert!(call.is_none(), "a subagent's launch has no call deadline");
        } else {
            assert_eq!((record.timeout, record.deadline_at), (None, None));
            let call = call.expect("the launch's call record");
            assert_eq!(call.deadline, Some(call.created_at + ten));
            assert_eq!(
                run.leader.launched_at,
                Some(call.created_at),
                "a retry keeps the first launch's deadline"
            );
        }
    }
}

fn run_with_isolated_rimz_home(test_name: &str, guard_env: &str, body: impl FnOnce()) {
    if std::env::var_os(guard_env).is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path())
            .env(guard_env, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    body();
}

#[test]
fn open_fresh_records_history_once_on_interactive_and_supervised_branches_and_skips_retries() {
    run_with_isolated_rimz_home(
        "launcher::execute::tests::open_fresh_records_history_once_on_interactive_and_supervised_branches_and_skips_retries",
        "RIMZ_TEST_HISTORY_OPEN_FRESH",
        || {
            let key = crate::config::CombinationKey::for_profile("brainstormer").unwrap();
            let fixture = Fixture::new();
            let mut fresh = fixture.fresh.clone();
            fresh.name = Some("first".into());
            fresh.history = Some(super::history::HistoryCandidate::Combination(
                key.clone(),
                crate::launch_history::LaunchOrigin::Palette,
            ));
            let backend = fake_backend::Backend::default();
            let LaunchOutcome::Opened(_) =
                open_fresh(fresh, None, &mut Unattended, &backend).unwrap()
            else {
                panic!("interactive launch did not open");
            };

            let mut supervised_fresh = fixture.fresh.clone();
            supervised_fresh.name = Some("second".into());
            supervised_fresh.history = Some(super::history::HistoryCandidate::Combination(
                key.clone(),
                crate::launch_history::LaunchOrigin::Shell,
            ));
            let LaunchOutcome::Opened(opened) = open_fresh(
                supervised_fresh,
                Some(fixture.leader()),
                &mut Unattended,
                &backend,
            )
            .unwrap() else {
                panic!("supervised launch did not open");
            };
            let run = opened.run.unwrap();
            let prev = run.record.run_id.clone();
            let retry = run.retry("try again".into(), prev);
            let PreparedState::Ready(retry_fresh) = retry.state else {
                panic!("expected ready retry");
            };
            assert!(
                retry_fresh.history.is_none(),
                "a supervised retry must not carry the first launch's history hit"
            );
            let LaunchOutcome::Opened(_) =
                open_fresh(*retry_fresh, retry.leader_run, &mut Unattended, &backend).unwrap()
            else {
                panic!("retry launch did not open");
            };

            let view = crate::launch_history::view(jiff::Timestamp::now(), |_| true).unwrap();
            assert_eq!(view.recents.len(), 1);
            assert_eq!(view.recents[0].key, key);
            assert_eq!(view.recents[0].stats.count, 2);
            assert_eq!(
                view.recents[0].stats.by_origin,
                crate::launch_history::OriginCounts {
                    palette: 1,
                    shell: 1,
                }
            );
        },
    );
}

#[test]
fn open_fresh_records_nothing_on_placement_or_bind_failure_and_ignores_history_write_errors() {
    run_with_isolated_rimz_home(
        "launcher::execute::tests::open_fresh_records_nothing_on_placement_or_bind_failure_and_ignores_history_write_errors",
        "RIMZ_TEST_HISTORY_FAILURE_PATHS",
        || {
            let key = crate::config::CombinationKey::for_profile("brainstormer").unwrap();

            // Placement failure records nothing on interactive or supervised branches.
            let fixture = Fixture::new();
            let mut fresh = fixture.fresh.clone();
            fresh.name = Some("fail-one".into());
            fresh.history = Some(super::history::HistoryCandidate::Combination(
                key.clone(),
                crate::launch_history::LaunchOrigin::Shell,
            ));
            let failing = fake_backend::Backend::default();
            *failing.tab_error.lock().unwrap() = Some(crate::mux::MuxErr::Command {
                program: "fake".into(),
                args: "new-window".into(),
                stderr: "mux down".into(),
            });
            assert!(open_fresh(fresh.clone(), None, &mut Unattended, &failing).is_err());

            fresh.name = Some("fail-two".into());
            *failing.tab_error.lock().unwrap() = Some(crate::mux::MuxErr::Command {
                program: "fake".into(),
                args: "new-window".into(),
                stderr: "mux down".into(),
            });
            assert!(open_fresh(fresh, Some(fixture.leader()), &mut Unattended, &failing).is_err());

            let view = crate::launch_history::view(jiff::Timestamp::now(), |_| true).unwrap();
            assert!(view.recents.is_empty(), "failed opens must record nothing");

            // Corrupt / newer combinations.json must never fail or block an opened launch.
            let path = crate::disk::paths::launch_history_path();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, r#"{"version": 99, "combinations": []}"#).unwrap();

            let mut fresh = fixture.fresh.clone();
            fresh.name = Some("corrupt-ok".into());
            fresh.history = Some(super::history::HistoryCandidate::Combination(
                key,
                crate::launch_history::LaunchOrigin::Palette,
            ));
            let ok_backend = fake_backend::Backend::default();
            assert!(matches!(
                open_fresh(fresh, None, &mut Unattended, &ok_backend),
                Ok(LaunchOutcome::Opened(_))
            ));
        },
    );
}

#[test]
fn open_fresh_records_team_history_once_for_multi_seat_layout_and_skips_failure_and_corrupt_file() {
    run_with_isolated_rimz_home(
        "launcher::execute::tests::open_fresh_records_team_history_once_for_multi_seat_layout_and_skips_failure_and_corrupt_file",
        "RIMZ_TEST_TEAM_HISTORY_OPEN_FRESH",
        || {
            let fixture = Fixture::new();
            let mut two_seat_layout = fixture.fresh.layout.clone();
            let second_cell = two_seat_layout.columns[0].rows[0].clone();
            two_seat_layout.columns[0].rows.push(second_cell);

            let mut fresh = fixture.fresh.clone();
            fresh.layout = two_seat_layout;
            fresh.history = Some(super::history::HistoryCandidate::Team(
                "duo".to_owned(),
                crate::launch_history::LaunchOrigin::Shell,
            ));
            let backend = fake_backend::Backend::default();
            let LaunchOutcome::Opened(_) =
                open_fresh(fresh.clone(), None, &mut Unattended, &backend).unwrap()
            else {
                panic!("team launch did not open");
            };

            let teams =
                crate::launch_history::view_teams(jiff::Timestamp::now(), |_| true).unwrap();
            assert_eq!(teams.len(), 1);
            assert_eq!(teams[0].team, "duo");
            assert_eq!(teams[0].stats.count, 1);
            assert_eq!(
                teams[0].stats.by_origin,
                crate::launch_history::OriginCounts {
                    palette: 0,
                    shell: 1,
                }
            );
            assert!(
                !crate::disk::paths::launch_history_path().exists(),
                "team launch must not create combinations.json"
            );

            let failing = fake_backend::Backend::default();
            *failing.tab_error.lock().unwrap() = Some(crate::mux::MuxErr::Command {
                program: "fake".into(),
                args: "new-window".into(),
                stderr: "mux down".into(),
            });
            assert!(open_fresh(fresh.clone(), None, &mut Unattended, &failing).is_err());
            let after_fail =
                crate::launch_history::view_teams(jiff::Timestamp::now(), |_| true).unwrap();
            assert_eq!(after_fail[0].stats.count, 1);

            let teams_path = crate::disk::paths::team_launch_history_path_under(
                &crate::disk::paths::rimz_home(),
            );
            std::fs::write(&teams_path, r#"{"version": 99, "teams": []}"#).unwrap();
            let mut corrupt_fresh = fresh;
            corrupt_fresh.history = Some(super::history::HistoryCandidate::Team(
                "duo".to_owned(),
                crate::launch_history::LaunchOrigin::Palette,
            ));
            assert!(matches!(
                open_fresh(corrupt_fresh, None, &mut Unattended, &backend),
                Ok(LaunchOutcome::Opened(_))
            ));
        },
    );
}

#[test]
fn open_fresh_records_middleware_assist_once_and_skips_retry_while_keeping_stamp() {
    use crate::agents::{MiddlewareFieldChange, MiddlewareStamp, MiddlewareValue};

    run_with_isolated_rimz_home(
        "launcher::execute::tests::open_fresh_records_middleware_assist_once_and_skips_retry_while_keeping_stamp",
        "RIMZ_TEST_MW_ASSIST_RETRY",
        || {
            let fixture = Fixture::new();
            let stamp = MiddlewareStamp::from_evaluation(
                vec![MiddlewareFieldChange {
                    field: "model".to_owned(),
                    before: None,
                    after: Some(MiddlewareValue::String("sonnet".to_owned())),
                }],
                vec!["routed".to_owned()],
            );
            let labels: std::collections::BTreeSet<String> = ["acct:work", "heavy"]
                .into_iter()
                .map(str::to_owned)
                .collect();
            let mut fresh = fixture.fresh.clone();
            for cell in fresh.layout.agent_cells_mut() {
                cell.launch.middleware = Some(Box::new(stamp.clone()));
                cell.launch.labels = labels.clone();
            }
            let mut failing_fresh = fresh.clone();
            failing_fresh.name = Some("mw-fail".into());
            let failing = fake_backend::Backend::default();
            *failing.tab_error.lock().unwrap() = Some(crate::mux::MuxErr::Command {
                program: "fake".into(),
                args: "new-window".into(),
                stderr: "mux down".into(),
            });
            assert!(
                open_fresh(
                    failing_fresh,
                    Some(fixture.leader()),
                    &mut Unattended,
                    &failing
                )
                .is_err()
            );
            let logs = crate::disk::paths::logs_dir();
            assert!(crate::harness::assist_log::recent(&logs, None).is_empty());

            fresh.name = Some("mw-ok".into());
            let backend = fake_backend::Backend::default();
            let LaunchOutcome::Opened(opened) =
                open_fresh(fresh, Some(fixture.leader()), &mut Unattended, &backend).unwrap()
            else {
                panic!("fresh launch did not open");
            };
            assert_eq!(
                opened.identities[0].launch.middleware.as_deref(),
                Some(&stamp)
            );
            assert_eq!(opened.identities[0].launch.labels, labels);
            let assists = crate::harness::assist_log::recent(&logs, None);
            assert_eq!(
                assists.len(),
                1,
                "fresh placement writes 1 assist: {assists:#?}"
            );
            assert!(matches!(
                &assists[0].assist,
                crate::harness::assist_log::Assist::MiddlewareChange { changes, notes, .. }
                    if changes == &stamp.changes && notes == &stamp.notes
            ));

            let run = opened.run.expect("supervised run");
            let retry_of = run.record.run_id.clone();
            let prepared_retry = run.retry("try again".to_owned(), retry_of);
            let PreparedState::Ready(retry_fresh) = prepared_retry.state else {
                panic!("retry must be ready");
            };
            let LaunchOutcome::Opened(retried) = open_fresh(
                *retry_fresh,
                prepared_retry.leader_run,
                &mut Unattended,
                &backend,
            )
            .unwrap() else {
                panic!("retry launch did not open");
            };
            let retry_stamp = retried.identities[0]
                .launch
                .middleware
                .as_deref()
                .expect("retry must carry middleware stamp");
            assert_eq!(retry_stamp, &stamp);
            assert_eq!(retried.identities[0].launch.labels, labels);
            let assists_after_retry = crate::harness::assist_log::recent(&logs, None);
            assert_eq!(
                assists_after_retry.len(),
                1,
                "supervised retry must not write a second assist"
            );

            let mut note_only_fresh = fixture.fresh.clone();
            note_only_fresh.name = Some("mw-note".into());
            let note_stamp =
                MiddlewareStamp::from_evaluation(Vec::new(), vec!["audit note".to_owned()]);
            for cell in note_only_fresh.layout.agent_cells_mut() {
                cell.launch.middleware = Some(Box::new(note_stamp.clone()));
            }
            let LaunchOutcome::Opened(note_opened) =
                open_fresh(note_only_fresh, None, &mut Unattended, &backend).unwrap()
            else {
                panic!("note-only launch did not open");
            };
            assert_eq!(
                note_opened.identities[0].launch.middleware.as_deref(),
                Some(&note_stamp)
            );
            assert_eq!(
                crate::harness::assist_log::recent(&logs, None).len(),
                1,
                "note-only launch must not write an assist"
            );

            let mut label_only_fresh = fixture.fresh.clone();
            label_only_fresh.name = Some("mw-label".into());
            for cell in label_only_fresh.layout.agent_cells_mut() {
                cell.launch.labels = labels.clone();
            }
            let LaunchOutcome::Opened(label_opened) =
                open_fresh(label_only_fresh, None, &mut Unattended, &backend).unwrap()
            else {
                panic!("label-only launch did not open");
            };
            assert!(label_opened.identities[0].launch.middleware.is_none());
            assert_eq!(label_opened.identities[0].launch.labels, labels);
            assert_eq!(
                crate::harness::assist_log::recent(&logs, None).len(),
                1,
                "label-only launch must not write an assist"
            );
        },
    );
}

#[test]
fn open_fresh_releases_reservations_before_placement_and_retry_mints_fresh_without_reserving() {
    run_with_isolated_rimz_home(
        "launcher::execute::tests::open_fresh_releases_reservations_before_placement_and_retry_mints_fresh_without_reserving",
        "RIMZ_TEST_OPEN_FRESH_RESERVATION_RELEASE",
        || {
            let reservation_files = || -> Vec<String> {
                let dir = crate::disk::paths::launch_reservations_dir();
                let Ok(entries) = std::fs::read_dir(dir) else {
                    return Vec::new();
                };
                let mut names: Vec<String> = entries
                    .filter_map(Result::ok)
                    .filter_map(|entry| {
                        let name = entry.file_name().to_str()?.to_owned();
                        (!name.starts_with('.')).then_some(name)
                    })
                    .collect();
                names.sort();
                names
            };
            let started_ids = || -> Vec<String> {
                let path = crate::disk::paths::launch_starts_path();
                let Ok(raw) = std::fs::read_to_string(path) else {
                    return Vec::new();
                };
                raw.lines()
                    .filter(|line| !line.is_empty())
                    .map(|line| {
                        let value: serde_json::Value = serde_json::from_str(line).unwrap();
                        value["seat_id"].as_str().unwrap().to_owned()
                    })
                    .collect()
            };

            let fixture = Fixture::new();
            let labels: std::collections::BTreeSet<String> =
                ["heavy"].into_iter().map(str::to_owned).collect();
            let ws_id = fixture.fresh.context.workspace.workspace_id.clone();

            let backend = fake_backend::Backend::default();
            let seat_pre_abort = crate::ids::AgentSessionId::from("seat-pre-abort-1");
            let crate::harness::throttle::AdmitOutcome::Admitted(pre_abort_admitted) =
                crate::harness::throttle::admit_reservations(
                    &[crate::harness::throttle::LaunchReservationSeat {
                        seat_id: seat_pre_abort.clone(),
                        workspace_id: ws_id.clone(),
                        labels: vec!["heavy".to_owned()],
                    }],
                    &[],
                    None,
                )
                .expect("write pre-commit abort reservation")
            else {
                panic!("expected admitted");
            };
            assert_eq!(
                reservation_files(),
                vec!["seat-pre-abort-1.json".to_owned()]
            );
            let mut pre_abort_fresh = fixture.fresh.clone();
            pre_abort_fresh.room = None;
            for cell in pre_abort_fresh.layout.agent_cells_mut() {
                cell.seat_id = Some(seat_pre_abort.clone());
                cell.launch.labels = labels.clone();
            }
            pre_abort_fresh.launch_reservations = pre_abort_admitted.reservations;
            assert!(
                open_fresh(
                    pre_abort_fresh,
                    Some(fixture.leader()),
                    &mut Unattended,
                    &backend
                )
                .is_err()
            );
            assert!(
                reservation_files().is_empty(),
                "abort before commit must drop reservation"
            );
            assert!(
                started_ids().is_empty(),
                "abort before commit must not write a start record"
            );

            let seat_abort = crate::ids::AgentSessionId::from("seat-abort-1");
            let crate::harness::throttle::AdmitOutcome::Admitted(abort_admitted) =
                crate::harness::throttle::admit_reservations(
                    &[crate::harness::throttle::LaunchReservationSeat {
                        seat_id: seat_abort.clone(),
                        workspace_id: ws_id.clone(),
                        labels: vec!["heavy".to_owned()],
                    }],
                    &[],
                    None,
                )
                .expect("write abort reservation")
            else {
                panic!("expected admitted");
            };
            let abort_guard = abort_admitted.reservations.expect("reservation guard");
            assert_eq!(reservation_files(), vec!["seat-abort-1.json".to_owned()]);
            let mut abort_fresh = fixture.fresh.clone();
            abort_fresh.layout = antigravity_with_limiting_mcps();
            for cell in abort_fresh.layout.agent_cells_mut() {
                cell.seat_id = Some(seat_abort.clone());
                cell.launch.labels = labels.clone();
            }
            abort_fresh.launch_reservations = Some(abort_guard);
            assert!(
                open_fresh(
                    abort_fresh,
                    Some(fixture.leader()),
                    &mut Unattended,
                    &backend
                )
                .is_err()
            );
            assert!(
                reservation_files().is_empty(),
                "compile failure after commit must leave no reservation"
            );
            assert_eq!(
                started_ids(),
                vec!["seat-abort-1".to_owned()],
                "compile failure after begin_agent_launch_batch runs after reservation commit"
            );

            let seat_ok = crate::ids::AgentSessionId::from("seat-commit-1");
            let crate::harness::throttle::AdmitOutcome::Admitted(ok_admitted) =
                crate::harness::throttle::admit_reservations(
                    &[crate::harness::throttle::LaunchReservationSeat {
                        seat_id: seat_ok.clone(),
                        workspace_id: ws_id,
                        labels: vec!["heavy".to_owned()],
                    }],
                    &[],
                    None,
                )
                .expect("write commit reservation")
            else {
                panic!("expected admitted");
            };
            let ok_guard = ok_admitted.reservations.expect("reservation guard");
            assert_eq!(reservation_files(), vec!["seat-commit-1.json".to_owned()]);
            let mut fresh = fixture.fresh.clone();
            for cell in fresh.layout.agent_cells_mut() {
                cell.seat_id = Some(seat_ok.clone());
                cell.launch.labels = labels.clone();
            }
            fresh.launch_reservations = Some(ok_guard);

            let failing_placement = fake_backend::Backend::default();
            *failing_placement.tab_error.lock().unwrap() = Some(crate::mux::MuxErr::Command {
                program: "fake".into(),
                args: "new-window".into(),
                stderr: "mux down".into(),
            });
            let mut fail_after_commit = fresh.clone();
            fail_after_commit.name = Some("fail-placement".into());
            assert!(
                open_fresh(
                    fail_after_commit,
                    Some(fixture.leader()),
                    &mut Unattended,
                    &failing_placement,
                )
                .is_err(),
                "placement error must fail"
            );
            assert!(
                reservation_files().is_empty(),
                "reservation must be released right after commit even if placement fails"
            );
            assert_eq!(
                started_ids(),
                vec!["seat-abort-1".to_owned(), "seat-commit-1".to_owned()],
                "commit at release site must record start even when placement fails"
            );

            let seat_retry = crate::ids::AgentSessionId::from("seat-retry-first");
            let crate::harness::throttle::AdmitOutcome::Admitted(retry_admitted) =
                crate::harness::throttle::admit_reservations(
                    &[crate::harness::throttle::LaunchReservationSeat {
                        seat_id: seat_retry.clone(),
                        workspace_id: fixture.fresh.context.workspace.workspace_id.clone(),
                        labels: vec!["heavy".to_owned()],
                    }],
                    &[],
                    None,
                )
                .expect("write retry reservation")
            else {
                panic!("expected admitted");
            };
            let retry_guard = retry_admitted.reservations.expect("reservation guard");
            let mut retry_first = fixture.fresh.clone();
            retry_first.name = Some("retry-first".into());
            for cell in retry_first.layout.agent_cells_mut() {
                cell.seat_id = Some(seat_retry.clone());
                cell.launch.labels = labels.clone();
            }
            retry_first.launch_reservations = Some(retry_guard);
            let LaunchOutcome::Opened(opened) = open_fresh(
                retry_first,
                Some(fixture.leader()),
                &mut Unattended,
                &backend,
            )
            .expect("first open") else {
                panic!("first launch did not open");
            };
            assert_eq!(opened.identities[0].agent_id, seat_retry);
            assert!(
                reservation_files().is_empty(),
                "reservation must be released after commit"
            );

            let run = opened.run.expect("supervised run");
            let retry_of = run.record.run_id.clone();
            let prepared_retry = run.retry("try again".to_owned(), retry_of);
            let PreparedState::Ready(retry_fresh) = prepared_retry.state else {
                panic!("retry must be ready");
            };
            assert!(
                retry_fresh.launch_reservations.is_none(),
                "retry must not carry launch reservation guard"
            );
            assert!(
                retry_fresh
                    .layout
                    .agent_cells()
                    .all(|cell| cell.seat_id.is_none()),
                "retry must not carry pre-allocated seat ids"
            );
            let LaunchOutcome::Opened(retried) = open_fresh(
                *retry_fresh,
                prepared_retry.leader_run,
                &mut Unattended,
                &backend,
            )
            .expect("retry open") else {
                panic!("retry launch did not open");
            };
            assert_ne!(
                retried.identities[0].agent_id, seat_retry,
                "retry must mint a fresh agent_id"
            );
            assert_eq!(retried.identities[0].launch.labels, labels);
            assert!(
                reservation_files().is_empty(),
                "retry must write no launch reservations"
            );
            assert_eq!(
                started_ids(),
                vec![
                    "seat-abort-1".to_owned(),
                    "seat-commit-1".to_owned(),
                    "seat-retry-first".to_owned(),
                ],
                "OpenedRun::retry must write no additional start record"
            );

            let starts_path = crate::disk::paths::launch_starts_path();
            std::fs::remove_file(&starts_path).unwrap();
            std::fs::create_dir_all(&starts_path).unwrap();
            let seat_fail_start = crate::ids::AgentSessionId::from("seat-fail-start");
            let crate::harness::throttle::AdmitOutcome::Admitted(fail_admitted) =
                crate::harness::throttle::admit_reservations(
                    &[crate::harness::throttle::LaunchReservationSeat {
                        seat_id: seat_fail_start.clone(),
                        workspace_id: fixture.fresh.context.workspace.workspace_id.clone(),
                        labels: vec!["heavy".to_owned()],
                    }],
                    &[],
                    None,
                )
                .expect("write reservation for failed append")
            else {
                panic!("expected admitted");
            };
            let mut fail_start_fresh = fixture.fresh.clone();
            fail_start_fresh.name = Some("fail-start".into());
            for cell in fail_start_fresh.layout.agent_cells_mut() {
                cell.seat_id = Some(seat_fail_start.clone());
                cell.launch.labels = labels.clone();
            }
            fail_start_fresh.launch_reservations = fail_admitted.reservations;
            let err = open_fresh(
                fail_start_fresh,
                Some(fixture.leader()),
                &mut Unattended,
                &backend,
            )
            .err()
            .expect("failed start append must fail launch");
            let msg = format!("{err:#}");
            assert!(
                msg.contains(&starts_path.display().to_string()),
                "failed start append must name {}, got: {msg}",
                starts_path.display()
            );
            assert!(
                reservation_files().is_empty(),
                "failed start append must drop reservation file on unwind"
            );
        },
    );
}

#[test]
fn racing_team_launches_open_each_seat_once() {
    let mut fixture = Fixture::new();
    let store = fixture.fresh.context.store.clone();
    fixture.fresh.lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        fixture.fresh.launch.cwd.display().to_string(),
    );
    fixture.fresh.team = Some(("forge".into(), Default::default()));
    fixture.fresh.named_worktree_lane = true;
    for cell in fixture.fresh.layout.agent_cells_mut() {
        cell.launch.role = Some("scout".into());
    }
    let mut late = fixture.fresh.clone();
    late.name = Some("late".into());
    let backend = fake_backend::Backend::default();

    let first = open_fresh(fixture.fresh, None, &mut Unattended, &backend).expect("first launch");
    assert!(matches!(first, LaunchOutcome::Opened(_)));
    let events = store.read_events().unwrap().len();

    let err = open_fresh(late, None, &mut Unattended, &backend)
        .err()
        .expect("a launch prepared before the first one wrote must refuse");
    assert_eq!(
        err.to_string(),
        "another launch just started these seats; run the launch again"
    );
    assert_eq!(store.read_events().unwrap().len(), events);
    assert_eq!(backend.tabs.lock().unwrap().len(), 1);
}

#[test]
fn fill_open_fresh_refuses_when_live_seat_ended_after_settle() {
    let mut fixture = Fixture::new();
    let store = fixture.fresh.context.store.clone();
    let workspace_id = fixture.fresh.context.workspace.workspace_id.clone();
    let worktree = fixture.fresh.launch.cwd.clone();
    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        worktree.display().to_string(),
    );
    let append = |signal| {
        let observation = crate::agents::AgentLifecycleObservation {
            agent_name: Some("lead-pet".into()),
            pane_id: Some(crate::ids::PaneId::parse("tmux:%99").unwrap()),
            runtime_owner: Some(crate::pane::RuntimeOwner::new(
                crate::pane::RuntimeOwnerKind::Agent,
                "lead-sess",
                std::process::id(),
                None,
            )),
            worktree_path: Some(worktree.display().to_string()),
            launch: crate::agents::LaunchParams {
                lane: Some(lane.clone()),
                team: Some("forge".into()),
                role: Some("lead".into()),
                launch_ordinal: Some(0),
                ..Default::default()
            },
            ..crate::agents::AgentLifecycleObservation::new(Some("lead-sess".into()), signal)
        };
        store
            .append_event(&crate::store::event::EventEnvelope::agent_lifecycle(
                workspace_id.clone(),
                "room",
                "claude",
                "Hook",
                &observation,
            ))
            .unwrap();
    };
    append(crate::agents::LifecycleSignal::Registered);

    let backend = fake_backend::Backend::default();
    let planned = fill::PlannedFill {
        team: "forge".into(),
        worktree_name: "topic".into(),
        missing_indices: vec![1],
        full_cells: vec![
            crate::harness::plan::CohortCell {
                kind: crate::ids::AgentKind::new_unchecked("claude"),
                role: Some("lead".into()),
                profile: None,
            },
            crate::harness::plan::CohortCell {
                kind: crate::ids::AgentKind::new_unchecked("claude"),
                role: Some("scout".into()),
                profile: None,
            },
        ],
        full_leader_index: Some(0),
        full_prompt_seat_index: Some(0),
    };
    let settle_launch = crate::launcher::LayoutLaunch {
        ask: crate::launcher::LayoutAsk::fresh(
            crate::harness::seat::SeatRequest::for_profile("forge"),
            crate::launcher::LaunchKnobs::default(),
        ),
        ..Default::default()
    };
    let (settled_lane, execution) = fill::settle(
        planned,
        Some(("topic".into(), worktree.clone())),
        &store,
        &backend,
        &settle_launch,
        None,
        None,
        crate::harness::ancestry::LaunchFocus::Keep,
        &mut Unattended,
    )
    .expect("settle must succeed while lead is live");

    append(crate::agents::LifecycleSignal::Ended);
    let events_before = store.read_events().unwrap().len();

    fixture.fresh.lane = settled_lane.unwrap_or(lane);
    fixture.fresh.team = Some(("forge".into(), Default::default()));
    fixture.fresh.named_worktree_lane = true;
    fixture.fresh.name = Some("scout".into());
    for cell in fixture.fresh.layout.agent_cells_mut() {
        cell.launch.role = Some("scout".into());
    }
    fixture.fresh.fill = Some(execution);

    let err = open_fresh(fixture.fresh, None, &mut Unattended, &backend)
        .err()
        .expect("live seat ending between settle and open_fresh must refuse");
    assert_eq!(
        err.to_string(),
        "a cohort member ended while this launch was starting; run the launch again"
    );
    assert_eq!(store.read_events().unwrap().len(), events_before);
    assert_eq!(backend.tabs.lock().unwrap().len(), 0);
}

#[test]
fn fill_prompt_failure_after_tab_open_before_queue_uses_fill_sentence() {
    let mut fixture = Fixture::new();
    let store = fixture.fresh.context.store.clone();
    fixture.fresh.name = Some("scout".into());
    fixture.fresh.prompt = None;
    fixture.fresh.prompt_index = None;
    fixture.fresh.leader_index = None;
    fixture.fresh.fill = Some(fill::FillExecution {
        team: "forge".into(),
        worktree_name: "topic".into(),
        started_label: "scout".into(),
        full_leader_index: Some(0),
        roster_slots: vec![
            FillRosterSlot::Held {
                handle: "lead".into(),
                name: Some("lead-pet".into()),
                kind: crate::ids::AgentKind::new_unchecked("claude"),
                login: None,
                model: None,
                tier: None,
            },
            FillRosterSlot::Fresh(0),
        ],
        tab_anchor: None,
        live_leader_prompt: Some(fill::LiveLeaderPrompt {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            launch_key: "lead-sess".into(),
            leader_handle: "lead".into(),
            prompt: "ship it".into(),
            focus: false,
        }),
        expected_seats: Vec::new(),
    });
    let events_log = store.paths().events_log.clone();
    let backend = fake_backend::Backend {
        on_open: Some(Box::new(move || {
            std::fs::remove_file(&events_log).unwrap();
            std::fs::create_dir(&events_log).unwrap();
        })),
        ..Default::default()
    };
    let err = open_fresh(fixture.fresh, None, &mut Unattended, &backend)
        .err()
        .expect("corrupt projection after tab open must fail");
    let rendered = err.to_string();
    assert!(
        rendered.starts_with("started scout, but the prompt did not reach @lead: ")
            && rendered.ends_with("; run the same launch again to send it"),
        "got: {rendered}"
    );
    assert!(
        err.chain()
            .any(|cause| cause.downcast_ref::<crate::store::StoreErr>().is_some()),
        "fill sentence must preserve the typed underlying error"
    );
}

#[test]
fn fill_tab_open_failure_omits_no_prompt_sent_for_fresh_leader_prompt() {
    let mut fresh_prompt_fixture = Fixture::new();
    fresh_prompt_fixture.fresh.name = Some("lead".into());
    fresh_prompt_fixture.fresh.prompt = Some("ship it".into());
    fresh_prompt_fixture.fresh.prompt_index = Some(0);
    fresh_prompt_fixture.fresh.leader_index = Some(0);
    fresh_prompt_fixture.fresh.fill = Some(fill::FillExecution {
        team: "forge".into(),
        worktree_name: "topic".into(),
        started_label: "lead".into(),
        full_leader_index: Some(0),
        roster_slots: vec![
            FillRosterSlot::Fresh(0),
            FillRosterSlot::Held {
                handle: "scout".into(),
                name: Some("scout-pet".into()),
                kind: crate::ids::AgentKind::new_unchecked("claude"),
                login: None,
                model: None,
                tier: None,
            },
        ],
        tab_anchor: None,
        live_leader_prompt: None,
        expected_seats: Vec::new(),
    });
    let backend = fake_backend::Backend {
        tab_error: Mutex::new(Some(crate::mux::MuxErr::Command {
            program: "tmux".into(),
            args: "split-window".into(),
            stderr: "no space for new pane".into(),
        })),
        ..Default::default()
    };
    let fresh_err = open_fresh(fresh_prompt_fixture.fresh, None, &mut Unattended, &backend)
        .err()
        .expect("tab error must fail");
    let fresh_rendered = format!("{fresh_err:#}");
    assert!(
        fresh_rendered.contains("forge#topic keeps its live seats")
            && !fresh_rendered.contains("no prompt was sent"),
        "failed tab open for fresh leader prompt must not claim no prompt was sent: {fresh_rendered}"
    );

    let mut live_prompt_fixture = Fixture::new();
    live_prompt_fixture.fresh.name = Some("scout".into());
    live_prompt_fixture.fresh.prompt = None;
    live_prompt_fixture.fresh.prompt_index = None;
    live_prompt_fixture.fresh.leader_index = None;
    live_prompt_fixture.fresh.fill = Some(fill::FillExecution {
        team: "forge".into(),
        worktree_name: "topic".into(),
        started_label: "scout".into(),
        full_leader_index: Some(0),
        roster_slots: vec![
            FillRosterSlot::Held {
                handle: "lead".into(),
                name: Some("lead-pet".into()),
                kind: crate::ids::AgentKind::new_unchecked("claude"),
                login: None,
                model: None,
                tier: None,
            },
            FillRosterSlot::Fresh(0),
        ],
        tab_anchor: None,
        live_leader_prompt: Some(fill::LiveLeaderPrompt {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            launch_key: "lead-sess".into(),
            leader_handle: "lead".into(),
            prompt: "ship it".into(),
            focus: false,
        }),
        expected_seats: Vec::new(),
    });
    let backend_live = fake_backend::Backend {
        tab_error: Mutex::new(Some(crate::mux::MuxErr::Command {
            program: "tmux".into(),
            args: "split-window".into(),
            stderr: "no space for new pane".into(),
        })),
        ..Default::default()
    };
    let live_err = open_fresh(
        live_prompt_fixture.fresh,
        None,
        &mut Unattended,
        &backend_live,
    )
    .err()
    .expect("tab error must fail");
    let live_rendered = format!("{live_err:#}");
    assert!(
        live_rendered.contains("forge#topic keeps its live seats; no prompt was sent"),
        "failed tab open for live leader prompt must still say no prompt was sent: {live_rendered}"
    );
}

#[test]
fn fill_prompt_post_queue_notice_failure_does_not_exit_error() {
    struct FailingNotice;
    impl Interaction for FailingNotice {
        fn cross_repo(&mut self, _: &crate::ResolvedWorkspace) -> anyhow::Result<bool> {
            Ok(true)
        }
        fn unmanaged_checkout(&mut self, _: &str, _: &Path) -> anyhow::Result<bool> {
            Ok(true)
        }
        fn notice(&mut self, _: Notice<'_>) -> anyhow::Result<()> {
            anyhow::bail!("stderr closed")
        }
    }

    let mut fixture = Fixture::new();
    let store = fixture.fresh.context.store.clone();
    let workspace_id = fixture.fresh.context.workspace.workspace_id.clone();
    let worktree = fixture.fresh.launch.cwd.clone();
    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        worktree.display().to_string(),
    );
    let append = |signal| {
        let observation = crate::agents::AgentLifecycleObservation {
            agent_name: Some("lead-pet".into()),
            pane_id: Some(crate::ids::PaneId::parse("tmux:%99").unwrap()),
            runtime_owner: Some(crate::pane::RuntimeOwner::new(
                crate::pane::RuntimeOwnerKind::Agent,
                "lead-sess",
                std::process::id(),
                None,
            )),
            worktree_path: Some(worktree.display().to_string()),
            launch: crate::agents::LaunchParams {
                lane: Some(lane.clone()),
                team: Some("forge".into()),
                role: Some("lead".into()),
                ..Default::default()
            },
            ..crate::agents::AgentLifecycleObservation::new(Some("lead-sess".into()), signal)
        };
        store
            .append_event(&crate::store::event::EventEnvelope::agent_lifecycle(
                workspace_id.clone(),
                "room",
                "claude",
                "Hook",
                &observation,
            ))
            .unwrap();
    };
    append(crate::agents::LifecycleSignal::Registered);
    append(crate::agents::LifecycleSignal::TurnStarted { turn_id: None });

    fixture.fresh.name = Some("scout".into());
    fixture.fresh.prompt = None;
    fixture.fresh.prompt_index = None;
    fixture.fresh.leader_index = None;
    fixture.fresh.fill = Some(fill::FillExecution {
        team: "forge".into(),
        worktree_name: "topic".into(),
        started_label: "scout".into(),
        full_leader_index: Some(0),
        roster_slots: vec![
            FillRosterSlot::Held {
                handle: "lead".into(),
                name: Some("lead-pet".into()),
                kind: crate::ids::AgentKind::new_unchecked("claude"),
                login: None,
                model: None,
                tier: None,
            },
            FillRosterSlot::Fresh(0),
        ],
        tab_anchor: None,
        live_leader_prompt: Some(fill::LiveLeaderPrompt {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            launch_key: "lead-sess".into(),
            leader_handle: "lead".into(),
            prompt: "ship it".into(),
            focus: true,
        }),
        expected_seats: Vec::new(),
    });
    let claude_dir = fixture._dir.path().join("claude-home");
    let frame_env = std::collections::BTreeMap::from([(
        "CLAUDE_CONFIG_DIR".to_owned(),
        claude_dir.display().to_string(),
    )]);
    crate::agents::find_definition("claude")
        .unwrap()
        .install_hooks(&frame_env, crate::agents::HookInstallOptions::default())
        .unwrap();
    let backend = fake_backend::Backend::default();
    let outcome = crate::utils::env::with_frame(frame_env, worktree, || {
        open_fresh(fixture.fresh, None, &mut FailingNotice, &backend)
    })
    .expect("post-queue notice failure must not exit error");
    assert!(matches!(outcome, LaunchOutcome::Opened(opened) if opened.fill.is_some()));
    assert_eq!(store.list_messages().unwrap().len(), 1);
}

#[test]
fn failed_team_seat_open_leaves_existing_team_run_running() {
    let mut fixture = Fixture::new();
    let store = fixture.fresh.context.store.clone();
    let worktree = fixture.fresh.launch.cwd.clone();
    let lane = crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        worktree.display().to_string(),
    );
    fixture.fresh.lane = lane.clone();
    fixture.fresh.team = Some((
        "forge".into(),
        crate::config::Team {
            leader: Some("lead".into()),
            ..Default::default()
        },
    ));
    let mut existing_leader = AgentState::stub(
        "claude",
        "launch_old_lead",
        crate::agents::AgentStatus::Idle,
    );
    existing_leader.launch_id = Some("launch_old_lead".into());
    existing_leader.name = Some("lead-pet".into());
    existing_leader.team = Some("forge".into());
    existing_leader.role = Some("lead".into());
    existing_leader.lane = Some(lane);
    existing_leader.worktree_path = Some(worktree.display().to_string());
    existing_leader.launched_by = Some(crate::agents::LaunchedBy {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        agent_id: "caller".into(),
    });
    let adapter = crate::agents::find_definition("claude").unwrap();
    let team_run = crate::harness::run::create_peer_prompt(
        store.paths(),
        &existing_leader,
        Some("caller"),
        adapter,
        "initial brief",
        &worktree,
        ReportTo::Launcher,
    )
    .unwrap()
    .expect("leader creates team run");
    assert_eq!(team_run.status, RunStatus::Pending);

    fixture.fresh.name = Some("scout".into());
    for cell in fixture.fresh.layout.agent_cells_mut() {
        cell.launch.team = Some("forge".into());
        cell.launch.role = Some("scout".into());
    }
    let backend = fake_backend::Backend {
        tab_error: Mutex::new(Some(crate::mux::MuxErr::Command {
            program: "fake".into(),
            args: "new-window".into(),
            stderr: "tab open failed".into(),
        })),
        ..Default::default()
    };
    let err = open_fresh(fixture.fresh, None, &mut Unattended, &backend)
        .err()
        .expect("failed tab open must error");
    assert!(format!("{err:#}").contains("tab open failed"), "{err:#}");

    let reread = crate::harness::run::load(store.paths(), &team_run.run_id).unwrap();
    assert_eq!(
        reread.status,
        RunStatus::Pending,
        "failing a fresh seat open must leave another launch's open team run non-terminal"
    );
}
