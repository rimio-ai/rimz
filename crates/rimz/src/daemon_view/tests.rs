use super::*;
use crate::agents::runtime_control::RuntimeControlReadiness;
use crate::ids::MuxName;
use std::path::PathBuf;

fn reopen_record(build: &str, project_root: &str) -> record::WorkspaceRecord {
    serde_json::from_value(serde_json::json!({
        "layout": 2,
        "workspace_id": "ws_0123456789abcdef01234567",
        "session_name": "room",
        "project_root": project_root,
        "updated_at": "2026-01-01T00:00:00Z",
        "rimz_build": build,
    }))
    .unwrap()
}

fn reopen_listing(panes: Vec<PaneRef>, authoritative: bool) -> PaneListing {
    PaneListing {
        authoritative,
        panes,
        views: Vec::new(),
        positions: Vec::new(),
        observed_at_ms: 0,
        session_focus: None,
        client_view: None,
        client_sample_withheld: false,
    }
}

#[test]
fn explicit_reopen_opens_only_authoritatively_closed_views_for_each_target() {
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let resolve = || {
        Some((
            reopen_record("current", "/project"),
            PathBuf::from("/build/rimz"),
        ))
    };
    let prepare_with_codex = |_: &record::WorkspaceRecord| {
        Some((crate::remote_control::ReadinessSnapshot::disabled(), true))
    };
    let prepare_without_codex = |_: &record::WorkspaceRecord| {
        Some((crate::remote_control::ReadinessSnapshot::disabled(), false))
    };

    let mut opened = Vec::new();
    assert_eq!(
        reopen_daemon_view_with(
            &workspace_id,
            "room",
            ReopenTarget::Dashboard,
            || Ok(reopen_listing(Vec::new(), true)),
            resolve,
            |_| panic!("dashboard reopen must not probe daemon readiness"),
            |view, _| {
                opened.push(view.name);
                Ok(BackgroundViewLaunch::Launched)
            },
        ),
        ReopenOutcome::Reopened,
    );
    assert_eq!(opened, [DASHBOARD_VIEW_NAME]);

    for mut current in [
        Ok(reopen_listing(
            vec![pane(None, Some(DASHBOARD_VIEW_NAME))],
            true,
        )),
        Ok(reopen_listing(Vec::new(), false)),
        Err(crate::mux::MuxErr::NoSessionToAddress),
    ] {
        assert_eq!(
            reopen_daemon_view_with(
                &workspace_id,
                "room",
                ReopenTarget::Dashboard,
                || std::mem::replace(&mut current, Ok(reopen_listing(Vec::new(), false))),
                resolve,
                prepare_with_codex,
                |_, _| panic!("must not open a present or unknown view"),
            ),
            ReopenOutcome::None,
        );
    }

    assert_eq!(
        reopen_daemon_view_with(
            &workspace_id,
            "room",
            ReopenTarget::Daemons,
            || Ok(reopen_listing(Vec::new(), true)),
            resolve,
            prepare_without_codex,
            |_, _| panic!("must not open empty daemons tab"),
        ),
        ReopenOutcome::NoDaemons,
    );

    let mut opened = Vec::new();
    assert_eq!(
        reopen_daemon_view_with(
            &workspace_id,
            "room",
            ReopenTarget::Daemons,
            || Ok(reopen_listing(Vec::new(), true)),
            resolve,
            prepare_with_codex,
            |view, _| {
                opened.push(view.name);
                Ok(BackgroundViewLaunch::Launched)
            },
        ),
        ReopenOutcome::Reopened,
    );
    assert_eq!(opened, [DAEMONS_VIEW_NAME]);

    let mut opened = Vec::new();
    assert_eq!(
        reopen_daemon_view_with(
            &workspace_id,
            "room",
            ReopenTarget::All,
            || Ok(reopen_listing(Vec::new(), true)),
            resolve,
            prepare_with_codex,
            |view, _| {
                opened.push(view.name);
                Ok(BackgroundViewLaunch::Launched)
            },
        ),
        ReopenOutcome::Reopened,
    );
    assert_eq!(opened, [DASHBOARD_VIEW_NAME, DAEMONS_VIEW_NAME]);

    let mut opened = Vec::new();
    assert_eq!(
        reopen_daemon_view_with(
            &workspace_id,
            "room",
            ReopenTarget::All,
            || Ok(reopen_listing(Vec::new(), true)),
            resolve,
            prepare_without_codex,
            |view, _| {
                opened.push(view.name);
                Ok(BackgroundViewLaunch::Launched)
            },
        ),
        ReopenOutcome::Reopened,
    );
    assert_eq!(opened, [DASHBOARD_VIEW_NAME]);

    assert_eq!(
        reopen_daemon_view_with(
            &workspace_id,
            "room",
            ReopenTarget::All,
            || Ok(reopen_listing(
                vec![pane(None, Some(DASHBOARD_VIEW_NAME))],
                true,
            )),
            resolve,
            prepare_without_codex,
            |_, _| panic!("must not open anything"),
        ),
        ReopenOutcome::None,
    );

    assert_eq!(
        reopen_daemon_view_with(
            &workspace_id,
            "room",
            ReopenTarget::Dashboard,
            || Ok(reopen_listing(Vec::new(), true)),
            resolve,
            prepare_with_codex,
            |_, _| Err(crate::mux::MuxErr::NoSessionToAddress),
        ),
        ReopenOutcome::Failed,
    );
    assert_eq!(
        reopen_daemon_view_with(
            &workspace_id,
            "room",
            ReopenTarget::Dashboard,
            || Ok(reopen_listing(Vec::new(), true)),
            resolve,
            prepare_with_codex,
            |_, _| Ok(BackgroundViewLaunch::AlreadyRunning),
        ),
        ReopenOutcome::None,
    );
    assert_eq!(
        reopen_daemon_view_with(
            &workspace_id,
            "room",
            ReopenTarget::Dashboard,
            || Ok(reopen_listing(Vec::new(), true)),
            resolve,
            prepare_with_codex,
            |_, _| Ok(BackgroundViewLaunch::Deferred),
        ),
        ReopenOutcome::Deferred,
    );
}

#[test]
fn explicit_reopen_skips_resolve_and_readiness_when_no_daemon_can_be_scheduled() {
    let dir = tempfile::tempdir().unwrap();
    let sidebar = test_sidebar_options(dir.path(), "rimz-no-daemons");
    let machine = crate::config::MachineConfig::default();

    let present = MockBackgroundMux::with_views(&[DASHBOARD_VIEW_NAME]);
    assert_eq!(
        reopen_daemon_view_for(
            &present,
            &sidebar,
            ReopenTarget::All,
            false,
            || panic!("present dashboard with no schedulable daemons must not resolve"),
            &machine,
        ),
        ReopenOutcome::None,
    );
    assert_eq!(
        present.opened_views.lock().unwrap().clone(),
        vec![DASHBOARD_VIEW_NAME.to_owned()],
    );

    let empty = MockBackgroundMux::new(Duration::ZERO);
    let lock = sidebar
        .runtime
        .sidebar_reconcile_lock(empty.name(), &sidebar.session_name);
    let held =
        crate::disk::lock::WorkspaceLock::acquire_with_timeout(&lock, Duration::from_secs(1))
            .expect("hold sidebar reconcile lock");
    assert_eq!(
        reopen_daemon_view_for(
            &empty,
            &sidebar,
            ReopenTarget::Daemons,
            false,
            || None,
            &machine,
        ),
        ReopenOutcome::NoDaemons,
    );
    drop(held);
    assert!(empty.opened_views.lock().unwrap().is_empty());

    let mut resolves = 0;
    assert_eq!(
        reopen_daemon_view_for(
            &empty,
            &sidebar,
            ReopenTarget::All,
            false,
            || {
                resolves += 1;
                Some((
                    reopen_record("current", "/project"),
                    PathBuf::from("/build/rimz"),
                ))
            },
            &machine,
        ),
        ReopenOutcome::Reopened,
    );
    assert_eq!(resolves, 1);
    assert_eq!(
        empty.opened_views.lock().unwrap().clone(),
        vec![DASHBOARD_VIEW_NAME.to_owned()],
    );
}

#[test]
fn explicit_reopen_refreshes_its_record_and_binary_after_readiness() {
    use std::cell::Cell;

    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let ready = Cell::new(false);
    let mut opened = None;
    let outcome = reopen_daemon_view_with(
        &workspace_id,
        "room",
        ReopenTarget::Daemons,
        || Ok(reopen_listing(Vec::new(), true)),
        || {
            let build = if ready.get() { "new" } else { "old" };
            Some((
                reopen_record(build, &format!("/project-{build}")),
                PathBuf::from(format!("/{build}/rimz")),
            ))
        },
        |record| {
            assert_eq!(record.rimz_build.as_deref(), Some("old"));
            ready.set(true);
            Some((crate::remote_control::ReadinessSnapshot::disabled(), true))
        },
        |view, binary| {
            opened = Some((
                view.panes[0].argv[0].clone(),
                view.panes[0].cwd.clone(),
                binary.to_path_buf(),
            ));
            Ok(BackgroundViewLaunch::Launched)
        },
    );
    assert_eq!(outcome, ReopenOutcome::Reopened);
    assert_eq!(
        opened,
        Some((
            "/new/rimz".to_owned(),
            PathBuf::from("/project-new"),
            PathBuf::from("/new/rimz"),
        ))
    );
}

#[test]
fn explicit_reopen_relists_and_resolves_after_readiness_before_opening() {
    use std::cell::Cell;

    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let ready = Cell::new(false);
    let mut opened = Vec::new();
    let outcome = reopen_daemon_view_with(
        &workspace_id,
        "room",
        ReopenTarget::All,
        || {
            let panes = if ready.get() {
                vec![pane(None, Some(DAEMONS_VIEW_NAME))]
            } else {
                Vec::new()
            };
            Ok(reopen_listing(panes, true))
        },
        || {
            let build = if ready.get() { "new" } else { "old" };
            Some((
                reopen_record(build, &format!("/project-{build}")),
                PathBuf::from(format!("/{build}/rimz")),
            ))
        },
        |record| {
            assert_eq!(record.rimz_build.as_deref(), Some("old"));
            ready.set(true);
            Some((crate::remote_control::ReadinessSnapshot::disabled(), true))
        },
        |view, rimz_bin| {
            opened.push((
                view.name,
                view.panes[0].argv[0].clone(),
                view.panes[0].cwd.clone(),
                rimz_bin.to_path_buf(),
            ));
            Ok(BackgroundViewLaunch::Launched)
        },
    );
    assert_eq!(outcome, ReopenOutcome::Reopened);
    assert_eq!(
        opened,
        vec![(
            DASHBOARD_VIEW_NAME.to_owned(),
            "/new/rimz".to_owned(),
            PathBuf::from("/project-new"),
            PathBuf::from("/new/rimz"),
        )]
    );
}

#[test]
fn explicit_reopen_refuses_inputs_that_become_unavailable_during_readiness() {
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let ready = std::cell::Cell::new(false);
    assert_eq!(
        reopen_daemon_view_with(
            &workspace_id,
            "room",
            ReopenTarget::Daemons,
            || Ok(reopen_listing(Vec::new(), true)),
            || (!ready.get())
                .then(|| (reopen_record("old", "/project"), PathBuf::from("/old/rimz"))),
            |_| {
                ready.set(true);
                Some((crate::remote_control::ReadinessSnapshot::disabled(), true))
            },
            |_, _| Ok(BackgroundViewLaunch::Launched),
        ),
        ReopenOutcome::Failed,
    );
}

#[test]
fn recorded_surplus_pane_is_awake_when_close_runs() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(id, dir.path()).unwrap();
    paths.ensure_dirs().unwrap();
    let pane: PaneId = "tmux:%3".parse().unwrap();
    crate::store::hibernate::record(
        &paths,
        crate::store::hibernate::Entry {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            agent_id: "test".into(),
            pane_id: pane.clone(),
            since: jiff::Timestamp::UNIX_EPOCH,
            wake_error: None,
            wake_retry: None,
            restart: None,
            reclaimed_bytes: 0,
            stage: crate::store::hibernate::Stage::Hibernating,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    assert!(close_surplus_panes_with(
        &paths,
        std::slice::from_ref(&pane),
        |pane| {
            crate::harness::hibernate::withdraw_pane_for_close(&paths, pane).unwrap();
            true
        },
        |_| {
            assert!(crate::store::hibernate::read(&paths).is_empty());
            true
        }
    ));
}

#[test]
fn unreadable_hibernation_record_skips_surplus_pane_close() {
    for corrupt_is_dir in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let id = WorkspaceId::from_project_root(dir.path());
        let paths = StatePaths::under(id, dir.path()).unwrap();
        paths.ensure_dirs().unwrap();
        std::fs::create_dir_all(paths.hibernation.parent().unwrap()).unwrap();
        if corrupt_is_dir {
            std::fs::create_dir(&paths.hibernation).unwrap();
        } else {
            std::fs::write(&paths.hibernation, "{not valid json").unwrap();
        }
        let pane: PaneId = "tmux:%3".parse().unwrap();
        let mut woke = 0;
        let mut closed = 0;
        let converged = close_surplus_panes_with(
            &paths,
            std::slice::from_ref(&pane),
            |_| {
                woke += 1;
                true
            },
            |_| {
                closed += 1;
                true
            },
        );
        assert!(
            !converged,
            "corrupt_is_dir={corrupt_is_dir}: unreadable hibernation record must not converge"
        );
        assert_eq!(
            (woke, closed),
            (0, 0),
            "corrupt_is_dir={corrupt_is_dir}: surplus pane must not wake or close when hibernation record cannot be read"
        );
    }
}

fn pane(command: Option<&str>, view_name: Option<&str>) -> PaneRef {
    pane_with_id("%1", command, view_name)
}

fn pane_with_id(raw: &str, command: Option<&str>, view_name: Option<&str>) -> PaneRef {
    PaneRef {
        pane_id: PaneId::from_parts(MuxName::Tmux, raw),
        session_name: "rimz-demo".to_owned(),
        view_id: Some("@1".to_owned()),
        view_kind: None,
        view_name: view_name.map(ToOwned::to_owned),
        title: None,
        is_floating: false,
        command: command.map(ToOwned::to_owned),
        foreground_cmdline: None,
        spawn_command: None,
        cwd: None,
        pane_pid: None,
        pane_process_start: None,
        hosted_agent_kind: None,
        hosted_agent_process_start: None,
        resumed_session_id: None,
        elevated_agent: None,
        first_seen_at_ms: None,
    }
}

fn spawned_pane_with_id(raw: &str, spawn_command: &str, view_name: Option<&str>) -> PaneRef {
    PaneRef {
        spawn_command: Some(spawn_command.to_owned()),
        ..pane_with_id(raw, Some("rimz"), view_name)
    }
}

fn spawned_pane(spawn_command: &str, view_name: Option<&str>) -> PaneRef {
    spawned_pane_with_id("%1", spawn_command, view_name)
}

fn host(argv: &[&str]) -> HostPane {
    HostPane {
        argv: argv.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd: PathBuf::from("/repo"),
    }
}

fn dashboard_view() -> DaemonView {
    DaemonView {
        name: DASHBOARD_VIEW_NAME.to_owned(),
        panes: vec![host(&[
            "rimz",
            "daemon",
            "content",
            "--workspace-id",
            "ws_0123456789abcdef01234567",
        ])],
        lead: true,
    }
}

fn daemons_view() -> DaemonView {
    DaemonView {
        name: DAEMONS_VIEW_NAME.to_owned(),
        panes: vec![
            host(&["rimz", "codex", "app-server", "serve"]),
            host(&["claude", "remote-control", "--spawn", "worktree"]),
        ],
        lead: false,
    }
}

fn background_specs() -> BackgroundViewSpecs {
    BackgroundViewSpecs {
        dashboard: dashboard_view(),
        daemons: daemons_view(),
    }
}

#[test]
fn effective_daemons_keeps_a_healthy_host_when_its_sibling_account_fails() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let mut record: record::WorkspaceRecord = serde_json::from_value(serde_json::json!({
        "layout": crate::disk::paths::WORKSPACE_LAYOUT,
        "workspace_id": workspace_id, "session_name": "rimz-demo", "project_root": dir.path(),
        "updated_at": "2026-01-01T00:00:00Z"
    }))
    .unwrap();
    record.pins = crate::ids::RoomLogins::from([
        (
            crate::ids::AgentKind::new_unchecked("claude"),
            "default".parse().unwrap(),
        ),
        (
            crate::ids::AgentKind::new_unchecked("codex"),
            "gone".parse().unwrap(),
        ),
    ]);
    let record_path = dir.path().join("workspace.json");
    std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    let machine: crate::config::MachineConfig =
        toml::from_str("[remote_control]\nclaude = true\n").unwrap();
    let envs = crate::remote_control::HostLoginEnvs::for_room(&record_path, &machine);
    let readiness = match envs {
        Ok(envs) => crate::remote_control::ReadinessSnapshot::probe_with(
            &machine.remote_control,
            &envs,
            Some(&record.project_root),
            |kind, _, _, _| {
                assert_eq!(kind, "claude", "the failed kind must not be probed");
                RuntimeControlReadiness::Ready {
                    host_argv: Some(vec!["claude".to_owned(), "remote-control".to_owned()]),
                }
            },
        ),
        Err(_) => crate::remote_control::ReadinessSnapshot::disabled(),
    };
    let view = ViewRoom::recorded(&workspace_id, "rimz-demo", &record, Path::new("/bin/rimz"))
        .daemons(&readiness, false)
        .expect("Claude host should keep the daemons view scheduled");
    assert!(
        view.panes
            .iter()
            .any(|host| host_marker(host) == Some(ManagedPaneMarker::ClaudeRemoteControl)),
        "a failed codex account must not close the healthy Claude host"
    );
    assert!(
        !ResolvedDaemonInputs::read(&record, &record_path, &machine)
            .stamp
            .claude_inputs
            .is_empty()
    );

    record.pins = crate::ids::RoomLogins::from([(
        crate::ids::AgentKind::new_unchecked("claude"),
        "gone".parse().unwrap(),
    )]);
    std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(
        ResolvedDaemonInputs::read(&record, &record_path, &machine)
            .stamp
            .claude_inputs
            .is_empty(),
        "a failed Claude account must not stamp ambient settings"
    );
}

#[test]
fn daemon_readiness_treats_unresolvable_room_accounts_as_off() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let record: record::WorkspaceRecord = serde_json::from_value(serde_json::json!({
        "layout": crate::disk::paths::WORKSPACE_LAYOUT,
        "workspace_id": workspace_id,
        "session_name": "rimz-demo",
        "project_root": dir.path(),
        "updated_at": "2026-01-01T00:00:00Z",
    }))
    .unwrap();
    let machine: crate::config::MachineConfig =
        toml::from_str("[remote_control]\nclaude = true\ncodex = true\n").unwrap();
    let host_envs = crate::remote_control::HostLoginEnvs::for_room(dir.path(), &machine);
    assert!(
        host_envs.is_err(),
        "reading a directory as workspace.json must fail room account resolution"
    );

    let readiness = daemon_readiness(&record, &machine, &host_envs);
    assert_eq!(
        readiness,
        crate::remote_control::ReadinessSnapshot::disabled()
    );
}

#[test]
fn daemons_view_spec_orders_the_ungated_broker_then_claude_and_omits_empty_tab() {
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").expect("valid id");
    let rimz_bin = Path::new("/usr/bin/rimz");
    let project_root = Path::new("/proj");
    let worktree_root = Path::new("/proj/wt");
    let claude_argv = vec![
        "claude".to_owned(),
        "remote-control".to_owned(),
        "--spawn".to_owned(),
        "worktree".to_owned(),
    ];
    let ready = || RuntimeControlReadiness::Ready {
        host_argv: Some(claude_argv.clone()),
    };
    let spec = |claude: RuntimeControlReadiness, codex_present| {
        let remote_control = crate::remote_control::ReadinessSnapshot::from_states(
            claude,
            RuntimeControlReadiness::Disabled,
        );
        ViewRoom {
            workspace_id: &workspace_id,
            session_name: "rimz-demo",
            project_root,
            worktree_root,
            rimz_bin,
        }
        .daemons(&remote_control, codex_present)
    };

    assert!(spec(RuntimeControlReadiness::Disabled, false).is_none());
    let codex = spec(RuntimeControlReadiness::Disabled, true).expect("codex view");
    assert_eq!(codex.name, DAEMONS_VIEW_NAME);
    assert!(!codex.lead);
    assert_eq!(codex.panes.len(), 1);
    assert_eq!(codex.panes[0].argv[0], "/usr/bin/rimz");
    assert!(codex.panes[0].argv.iter().any(|arg| arg == "app-server"));
    assert_eq!(codex.panes[0].cwd, worktree_root);

    assert!(
        spec(
            RuntimeControlReadiness::Uninstalled(crate::blocker::Blocker::new(
                "Claude is not installed"
            )),
            false,
        )
        .is_none()
    );
    let claude = spec(ready(), false).expect("claude view");
    assert_eq!(claude.name, DAEMONS_VIEW_NAME);
    assert!(!claude.lead);
    assert_eq!(claude.panes.len(), 1);
    let mut wrapped = vec![
        "/usr/bin/rimz".to_owned(),
        "daemon".to_owned(),
        "host".to_owned(),
        "--workspace-id".to_owned(),
        workspace_id.to_string(),
        "--".to_owned(),
    ];
    wrapped.extend(claude_argv.clone());
    assert_eq!(claude.panes[0].argv, wrapped);
    assert_eq!(claude.panes[0].cwd, project_root);

    let pair = spec(ready(), true).expect("both hosts");
    assert_eq!(pair.panes.len(), 2);
    assert!(pair.panes[0].argv.iter().any(|arg| arg == "app-server"));
    assert_eq!(pair.panes[1].argv, wrapped);
}

#[test]
fn dashboard_view_spec_leads_with_one_stats_supervisor_carrying_workspace_id() {
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let view = ViewRoom {
        workspace_id: &workspace_id,
        session_name: "rimz-demo",
        project_root: Path::new("/proj"),
        worktree_root: Path::new("/proj/wt"),
        rimz_bin: Path::new("/usr/bin/rimz"),
    }
    .dashboard();
    assert_eq!(view.name, DASHBOARD_VIEW_NAME);
    assert!(view.lead);
    assert_eq!(
        view.panes,
        vec![HostPane {
            argv: vec![
                "/usr/bin/rimz".to_owned(),
                "daemon".to_owned(),
                "content".to_owned(),
                "--workspace-id".to_owned(),
                workspace_id.to_string(),
            ],
            cwd: PathBuf::from("/proj/wt"),
        }]
    );
}

#[test]
fn planner_chains_missing_daemons_side_by_side_in_spec_order() {
    let view = daemons_view();
    let mut panes = vec![pane_with_id(
        "%1",
        Some(crate::pane::SIDEBAR_CHROME_TITLE),
        Some(DAEMONS_VIEW_NAME),
    )];

    let RepairStep::Spawn {
        pane: broker,
        anchor_pane_id,
        direction,
    } = next_repair_step(&panes, &view)
    else {
        panic!("broker spawn")
    };
    assert_eq!(
        host_marker(&broker),
        Some(ManagedPaneMarker::CodexAppServer)
    );
    assert_eq!(anchor_pane_id.raw(), "%1");
    assert_eq!(direction, SplitDirection::Right);
    panes.push(spawned_pane_with_id(
        "%2",
        &broker.argv.join(" "),
        Some(DAEMONS_VIEW_NAME),
    ));

    let RepairStep::Spawn {
        pane: claude,
        anchor_pane_id,
        direction,
    } = next_repair_step(&panes, &view)
    else {
        panic!("Claude spawn")
    };
    assert_eq!(
        host_marker(&claude),
        Some(ManagedPaneMarker::ClaudeRemoteControl)
    );
    assert_eq!(anchor_pane_id.raw(), "%2");
    assert_eq!(direction, SplitDirection::Right);
}

#[test]
fn planner_restores_missing_leading_host_left_of_trailing_host() {
    let view = daemons_view();
    let claude = spawned_pane_with_id(
        "%3",
        "claude remote-control --spawn worktree",
        Some(DAEMONS_VIEW_NAME),
    );
    let with_sidebar = [
        pane_with_id(
            "%1",
            Some(crate::pane::SIDEBAR_CHROME_TITLE),
            Some(DAEMONS_VIEW_NAME),
        ),
        claude.clone(),
    ];
    let without_sidebar = [claude];

    for panes in [&with_sidebar[..], &without_sidebar[..]] {
        let RepairStep::Spawn {
            pane,
            anchor_pane_id,
            direction,
        } = next_repair_step(panes, &view)
        else {
            panic!("broker spawn")
        };
        assert_eq!(host_marker(&pane), Some(ManagedPaneMarker::CodexAppServer));
        assert_eq!(anchor_pane_id.raw(), "%3");
        assert_eq!(direction, SplitDirection::Left);
    }
}

#[test]
fn planner_creates_dashboard_stats_right_of_the_sidebar() {
    let view = dashboard_view();
    let sidebar = pane_with_id(
        "%1",
        Some(crate::pane::SIDEBAR_CHROME_TITLE),
        Some(DASHBOARD_VIEW_NAME),
    );
    let RepairStep::Spawn {
        pane,
        anchor_pane_id,
        direction,
    } = next_repair_step(std::slice::from_ref(&sidebar), &view)
    else {
        panic!("dashboard stats spawn")
    };

    assert_eq!(host_marker(&pane), Some(ManagedPaneMarker::DashboardStats));
    assert_eq!(anchor_pane_id, sidebar.pane_id);
    assert_eq!(direction, SplitDirection::Right);
}

#[test]
fn planner_keeps_closed_dashboard_closed_and_auto_opens_scheduled_daemons() {
    let outside = pane(Some("zsh"), Some("work"));
    for panes in [&[][..], std::slice::from_ref(&outside)] {
        assert_eq!(next_repair_step(panes, &dashboard_view()), RepairStep::Done);
        assert_eq!(
            next_repair_step(panes, &daemons_view()),
            RepairStep::Open,
            "absent daemons tab with scheduled hosts must auto-open",
        );
        assert_eq!(
            next_repair_step(panes, &empty_daemons_view()),
            RepairStep::Done,
            "absent daemons tab without scheduled hosts stays absent",
        );
    }
}

#[test]
fn managed_pane_reconciliation_scopes_matching_strictly_by_view_name() {
    let present = [
        spawned_pane(
            "rimz daemon content --workspace-id ws_0123456789abcdef01234567",
            Some(DAEMONS_VIEW_NAME),
        ),
        spawned_pane("rimz codex app-server serve", Some(DAEMONS_VIEW_NAME)),
        pane(Some("user shell"), Some(DAEMONS_VIEW_NAME)),
        spawned_pane("claude remote-control --spawn worktree", Some("work")),
        spawned_pane(
            "claude remote-control --spawn worktree",
            Some(DASHBOARD_VIEW_NAME),
        ),
    ];

    let dashboard = managed_pane_reconciliation(&dashboard_view(), &present);
    assert_eq!(dashboard.spawn.len(), 1);
    assert!(dashboard.close.is_empty());

    let missing = managed_pane_reconciliation(&daemons_view(), &present)
        .spawn
        .into_iter()
        .map(|host| host.argv.join(" "))
        .collect::<Vec<_>>();
    assert_eq!(missing, vec!["claude remote-control --spawn worktree"]);
}

#[test]
fn title_identity_prevents_respawn_after_foreground_command_churn() {
    let mut daemon_host = pane_with_id("%9", Some("claude-sdk"), Some(DAEMONS_VIEW_NAME));
    daemon_host.title = Some("claude remote-control --spawn worktree".to_owned());
    let reconciliation = managed_pane_reconciliation(&daemons_view(), &[daemon_host]);
    assert!(
        !reconciliation
            .spawn
            .iter()
            .any(|host| host_marker(host) == Some(ManagedPaneMarker::ClaudeRemoteControl))
    );

    let mut content = pane_with_id(
        "%8",
        Some("rimz stats --refresh --hold"),
        Some(DASHBOARD_VIEW_NAME),
    );
    content.title =
        Some("rimz daemon content --workspace-id ws_0123456789abcdef01234567".to_owned());
    let reconciliation = managed_pane_reconciliation(&dashboard_view(), &[content]);
    assert!(reconciliation.spawn.is_empty());
}

#[test]
fn reconciliation_closes_surplus_managed_panes_but_keeps_the_oldest() {
    let panes = [
        spawned_pane_with_id(
            "%9",
            "claude remote-control --spawn worktree",
            Some(DAEMONS_VIEW_NAME),
        ),
        spawned_pane_with_id(
            "%7",
            "claude remote-control --spawn worktree",
            Some(DAEMONS_VIEW_NAME),
        ),
        spawned_pane_with_id(
            "%3",
            "claude remote-control --spawn worktree",
            Some(DAEMONS_VIEW_NAME),
        ),
    ];

    assert_eq!(
        managed_pane_reconciliation(&daemons_view(), &panes).close,
        vec![
            PaneId::from_parts(MuxName::Tmux, "%7"),
            PaneId::from_parts(MuxName::Tmux, "%9"),
        ]
    );
}

#[test]
fn disabled_claude_host_selection_uses_title_and_stays_in_rimzd() {
    let mut daemon_host = pane_with_id("%4", Some("claude-sdk"), Some(DAEMONS_VIEW_NAME));
    daemon_host.title = Some("claude remote-control --spawn worktree".to_owned());
    let daemon_host_id = daemon_host.pane_id.clone();
    let mut working_host = pane_with_id("%5", Some("claude-sdk"), Some("work"));
    working_host.title = Some("claude remote-control --spawn worktree".to_owned());
    let mut dashboard_host = pane_with_id("%6", Some("claude-sdk"), Some(DASHBOARD_VIEW_NAME));
    dashboard_host.title = Some("claude remote-control --spawn worktree".to_owned());
    let user_pane = spawned_pane("nvim remote-control.md", Some(DAEMONS_VIEW_NAME));
    let panes = [daemon_host, working_host, dashboard_host, user_pane];

    assert_eq!(
        managed_pane_reconciliation(&empty_daemons_view(), &panes).close,
        vec![daemon_host_id]
    );
    assert!(
        managed_pane_reconciliation(&daemons_view(), &panes)
            .close
            .is_empty()
    );
    assert!(
        managed_pane_reconciliation(&dashboard_view(), &panes)
            .close
            .is_empty()
    );
}

#[test]
fn claude_host_presence_requires_the_managed_pane_marker_in_rimzd() {
    let managed = spawned_pane(
        "claude remote-control --spawn worktree",
        Some(DAEMONS_VIEW_NAME),
    );
    let in_dashboard = spawned_pane(
        "claude remote-control --spawn worktree",
        Some(DASHBOARD_VIEW_NAME),
    );
    let user_session = spawned_pane("claude", Some("work"));
    let mut managed_after_churn = pane(Some("claude-sdk"), Some(DAEMONS_VIEW_NAME));
    managed_after_churn.title = Some("claude remote-control --spawn worktree".to_owned());

    assert!(claude_host_present(&[managed, user_session.clone()]));
    assert!(claude_host_present(&[managed_after_churn]));
    assert!(!claude_host_present(&[user_session, in_dashboard]));
}

#[test]
fn wrapped_and_unwrapped_claude_hosts_keep_their_markers() {
    let commands = [
        "claude remote-control --spawn worktree",
        "rimz daemon host --workspace-id ws_0123456789abcdef01234567 -- env CLAUDE_CONFIG_DIR=/account claude remote-control --spawn worktree",
        "/home/app-server/.rimz/builds/current/rimz daemon host --workspace-id ws_0123456789abcdef01234567 -- claude remote-control --spawn worktree",
        "/home/loop/.rimz/builds/current/rimz daemon host --workspace-id ws_0123456789abcdef01234567 -- claude remote-control --spawn worktree",
    ];
    let markers: Vec<_> = commands
        .iter()
        .map(|command| {
            (
                command_marker(command),
                command_matches_marker(command, &ManagedPaneMarker::ClaudeRemoteControl),
                command_matches_marker(command, &ManagedPaneMarker::CodexAppServer),
                command_matches_marker(command, &ManagedPaneMarker::DashboardStats),
                claude_host_present(&[spawned_pane(command, Some(DAEMONS_VIEW_NAME))]),
            )
        })
        .collect();
    assert_eq!(
        markers,
        vec![
            (
                Some(ManagedPaneMarker::ClaudeRemoteControl),
                true,
                false,
                false,
                true
            );
            commands.len()
        ],
    );
}

fn healthy_background_frame(now_ms: u64, mux: MuxName) -> crate::sidebar::frame::PaneFrame {
    let mut panes = vec![
        spawned_pane_with_id(
            "%2",
            "rimz daemon content --workspace-id ws_0123456789abcdef01234567",
            Some(DASHBOARD_VIEW_NAME),
        ),
        spawned_pane_with_id("%3", "rimz codex app-server serve", Some(DAEMONS_VIEW_NAME)),
        spawned_pane_with_id(
            "%4",
            "claude remote-control --spawn worktree",
            Some(DAEMONS_VIEW_NAME),
        ),
    ];
    for (index, pane) in panes.iter_mut().enumerate() {
        pane.pane_id = PaneId::from_parts(mux, format!("{}", index + 2));
        pane.session_name = "rimz-demo".to_owned();
        pane.view_id = Some(if index == 0 {
            "@1".to_owned()
        } else {
            "@2".to_owned()
        });
    }
    crate::sidebar::frame::assemble_frame(panes, now_ms, "rimz-demo".to_owned())
}

fn tracker_stamp(root: &Path, generation: u64) -> DaemonViewInputsStamp {
    DaemonViewInputsStamp {
        config_generation: generation,
        workspace: DaemonWorkspaceInputs {
            project_root: root.join("project"),
            worktree_root: root.join("worktree"),
            remote_control_off: Default::default(),
        },
        rimz_bin: StampedPath::of(&root.join("rimz")),
        claude_bin: Some(StampedPath::of(&root.join("claude"))),
        codex_bin: Some(StampedPath::of(&root.join("codex"))),
        claude_inputs: vec![
            StampedPath::of(&root.join("settings.json")),
            StampedPath::of(&root.join(".claude.json")),
        ],
    }
}

#[test]
fn daemon_workspace_inputs_ignore_fields_that_do_not_shape_the_view() {
    let mut record = record::WorkspaceRecord {
        layout: 2,
        workspace_id: WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap(),
        project_root: PathBuf::from("/repo"),
        worktree_root: Some(PathBuf::from("/repo/worktree")),
        session_name: "rimz-demo".to_owned(),
        root_class: crate::workspace::RootClass::Repo,
        rimz_bin: Some(PathBuf::from("/usr/bin/rimz")),
        rimz_build: Some("build".to_owned()),
        host_pid_ns: None,
        pins: Default::default(),
        remote_control_off: Default::default(),
        agent_shell: None,
        terminal_path: None,
        skipped: Vec::new(),
        updated_at: jiff::Timestamp::from_second(1_750_000_000).unwrap(),
    };
    let inputs = DaemonWorkspaceInputs::from_record(&record);

    record.updated_at = jiff::Timestamp::from_second(1_750_000_001).unwrap();
    record.rimz_bin = Some(PathBuf::from("/other/rimz"));
    assert_eq!(DaemonWorkspaceInputs::from_record(&record), inputs);

    record.worktree_root = Some(PathBuf::from("/repo/other"));
    assert_ne!(DaemonWorkspaceInputs::from_record(&record), inputs);

    let inputs = DaemonWorkspaceInputs::from_record(&record);
    record.remote_control_off = BTreeSet::from([crate::ids::AgentKind::new_unchecked("claude")]);
    assert_ne!(
        DaemonWorkspaceInputs::from_record(&record),
        inputs,
        "a run-only waiver rebuilds the view"
    );
}

#[test]
fn a_waived_claude_host_gets_no_host_pane_though_machine_config_enables_it() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let mut record: record::WorkspaceRecord = serde_json::from_value(serde_json::json!({
        "layout": crate::disk::paths::WORKSPACE_LAYOUT,
        "workspace_id": workspace_id, "session_name": "rimz-demo", "project_root": dir.path(),
        "updated_at": "2026-01-01T00:00:00Z"
    }))
    .unwrap();
    let machine: crate::config::MachineConfig =
        toml::from_str("[remote_control]\nclaude = true\n").unwrap();
    let envs = crate::remote_control::HostLoginEnvs::ambient();
    let view_for = |record: &record::WorkspaceRecord| {
        let room = crate::remote_control::room_config(&machine.remote_control, record);
        let readiness = crate::remote_control::ReadinessSnapshot::probe_with(
            &room,
            &envs,
            Some(&record.project_root),
            |_, enabled, _, _| {
                if enabled {
                    RuntimeControlReadiness::Ready {
                        host_argv: Some(vec!["claude".to_owned(), "remote-control".to_owned()]),
                    }
                } else {
                    RuntimeControlReadiness::Disabled
                }
            },
        );
        ViewRoom::recorded(&workspace_id, "rimz-demo", record, Path::new("/bin/rimz"))
            .daemons(&readiness, false)
    };

    assert!(
        view_for(&record)
            .expect("claude host scheduled")
            .panes
            .iter()
            .any(|host| host_marker(host) == Some(ManagedPaneMarker::ClaudeRemoteControl))
    );
    record.remote_control_off = BTreeSet::from([crate::ids::AgentKind::new_unchecked("claude")]);
    assert!(view_for(&record).is_none());
}

#[test]
fn daemon_tracker_skips_stable_healthy_frames_and_retries_failures() {
    use std::cell::Cell;

    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let mut tracker = DaemonRepairTracker::new(workspace_id, "rimz-demo".to_owned());
    let now_ms = crate::utils::time::unix_now_ms();
    let healthy = healthy_background_frame(now_ms, MuxName::Tmux);
    let builds = Cell::new(0);
    let repairs = Cell::new(0);
    let stamp = tracker_stamp(dir.path(), 1);

    tracker.maintain_with(
        stamp.clone(),
        Some(&healthy),
        now_ms,
        || {
            builds.set(builds.get() + 1);
            background_specs()
        },
        |_| {
            repairs.set(repairs.get() + 1);
            RepairOutcome::Converged
        },
    );
    assert_eq!((builds.get(), repairs.get()), (1, 1));

    let spawns = crate::proc::testkit::spawn_count();
    tracker.maintain_with(
        stamp.clone(),
        Some(&healthy),
        now_ms,
        || {
            builds.set(builds.get() + 1);
            background_specs()
        },
        |_| {
            repairs.set(repairs.get() + 1);
            RepairOutcome::Converged
        },
    );
    assert_eq!((builds.get(), repairs.get()), (1, 1));
    assert_eq!(crate::proc::testkit::spawn_count(), spawns);

    let mut changed = healthy.clone();
    let mut shell = pane_with_id("%20", Some("zsh"), Some(DASHBOARD_VIEW_NAME));
    shell.session_name = "rimz-demo".to_owned();
    let mut refs = changed.to_pane_refs();
    refs.push(shell);
    changed = crate::sidebar::frame::assemble_frame(refs, now_ms, "rimz-demo".to_owned());
    for frame in [&changed, &changed, &healthy] {
        tracker.maintain_with(
            stamp.clone(),
            Some(frame),
            now_ms,
            || panic!("membership alone must not rebuild the spec"),
            |_| {
                repairs.set(repairs.get() + 1);
                RepairOutcome::Converged
            },
        );
    }
    assert_eq!(
        (builds.get(), repairs.get()),
        (1, 3),
        "each new id set repairs once"
    );

    tracker.maintain_with(
        tracker_stamp(dir.path(), 2),
        Some(&changed),
        now_ms,
        || {
            builds.set(builds.get() + 1);
            background_specs()
        },
        |_| {
            repairs.set(repairs.get() + 1);
            RepairOutcome::Retry
        },
    );
    assert_eq!((builds.get(), repairs.get()), (2, 4));

    tracker.maintain_with(
        tracker_stamp(dir.path(), 2),
        Some(&healthy),
        now_ms,
        || panic!("unchanged inputs must not rebuild"),
        |_| {
            repairs.set(repairs.get() + 1);
            RepairOutcome::Converged
        },
    );
    assert_eq!((builds.get(), repairs.get()), (2, 5));
    tracker.maintain_with(
        tracker_stamp(dir.path(), 2),
        Some(&healthy),
        now_ms,
        || panic!("stable inputs must not rebuild"),
        |_| panic!("a converged, unchanged frame must not repair"),
    );
}

#[test]
fn daemon_tracker_skips_repair_when_input_stamp_changes_but_specs_match() {
    use std::cell::Cell;

    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let mut tracker = DaemonRepairTracker::new(workspace_id, "rimz-demo".to_owned());
    let now_ms = crate::utils::time::unix_now_ms();
    let healthy = healthy_background_frame(now_ms, MuxName::Tmux);
    let builds = Cell::new(0);
    let repairs = Cell::new(0);

    tracker.maintain_with(
        tracker_stamp(dir.path(), 1),
        Some(&healthy),
        now_ms,
        || {
            builds.set(builds.get() + 1);
            background_specs()
        },
        |_| {
            repairs.set(repairs.get() + 1);
            RepairOutcome::Converged
        },
    );
    assert_eq!((builds.get(), repairs.get()), (1, 1));

    tracker.maintain_with(
        tracker_stamp(dir.path(), 2),
        Some(&healthy),
        now_ms,
        || {
            builds.set(builds.get() + 1);
            background_specs()
        },
        |_| {
            repairs.set(repairs.get() + 1);
            RepairOutcome::Converged
        },
    );
    assert_eq!(
        (builds.get(), repairs.get()),
        (2, 1),
        "rebuilt specs equal to cached specs must not trigger redundant repair on a settled frame"
    );

    tracker.maintain_with(
        tracker_stamp(dir.path(), 3),
        Some(&healthy),
        now_ms,
        || {
            builds.set(builds.get() + 1);
            BackgroundViewSpecs {
                dashboard: dashboard_view(),
                daemons: empty_daemons_view(),
            }
        },
        |_| {
            repairs.set(repairs.get() + 1);
            RepairOutcome::Converged
        },
    );
    assert_eq!(
        (builds.get(), repairs.get()),
        (3, 2),
        "rebuilt specs that differ from cached specs must trigger repair"
    );
}

#[test]
fn daemon_frame_classifier_repairs_bad_truth_and_handles_absent_views() {
    let now_ms = crate::utils::time::unix_now_ms();
    let specs = background_specs();
    let no_daemons = BackgroundViewSpecs {
        dashboard: dashboard_view(),
        daemons: empty_daemons_view(),
    };
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let healthy = healthy_background_frame(now_ms, mux);
        assert!(daemon_frame_is_settled(
            Some(&healthy),
            "rimz-demo",
            &specs,
            now_ms
        ));

        let mut missing = healthy.clone();
        missing
            .tabs
            .iter_mut()
            .find(|tab| tab.name.as_deref() == Some(DAEMONS_VIEW_NAME))
            .unwrap()
            .panes
            .pop();
        assert!(!daemon_frame_is_settled(
            Some(&missing),
            "rimz-demo",
            &specs,
            now_ms
        ));
        assert!(!daemon_frame_is_settled(
            Some(&healthy),
            "other",
            &specs,
            now_ms
        ));
        assert!(!daemon_frame_is_settled(
            Some(&healthy),
            "rimz-demo",
            &specs,
            now_ms + crate::sidebar::timing::EVENT_PANE_TTL.as_millis() as u64 + 1,
        ));

        let both_closed = crate::sidebar::frame::assemble_frame(
            vec![pane(Some("zsh"), Some("work"))],
            now_ms,
            "rimz-demo".to_owned(),
        );
        assert!(daemon_frame_is_settled(
            Some(&both_closed),
            "rimz-demo",
            &no_daemons,
            now_ms
        ));
        assert!(!daemon_frame_is_settled(
            Some(&both_closed),
            "rimz-demo",
            &specs,
            now_ms
        ));

        let mut only_dashboard_closed = healthy.clone();
        only_dashboard_closed
            .tabs
            .retain(|tab| tab.name.as_deref() != Some(DASHBOARD_VIEW_NAME));
        assert!(daemon_frame_is_settled(
            Some(&only_dashboard_closed),
            "rimz-demo",
            &specs,
            now_ms
        ));
    }
}

#[test]
fn dashboard_stats_marker_requires_managed_rimz_supervisor_argv() {
    let cases = [
        (
            "rimz daemon content --workspace-id ws_0123456789abcdef01234567",
            true,
        ),
        (
            "/state/builds/current/rimz daemon content --workspace-id ws_0123456789abcdef01234567",
            true,
        ),
        (
            "/usr/bin/rimz daemon content --workspace-id=ws_0123456789abcdef01234567",
            true,
        ),
        (
            "env FOO=1 /usr/bin/rimz daemon content --workspace-id ws_0123456789abcdef01234567",
            true,
        ),
        ("nvim daemon content", false),
        (
            "nvim daemon content --workspace-id ws_0123456789abcdef01234567",
            false,
        ),
        ("rimz daemon content", false),
        ("rimz daemon content --workspace-id", false),
        ("rimz daemon content --workspace-id=", false),
        ("rimz daemon content --workspace-id --other", false),
        (
            "echo rimz daemon content --workspace-id ws_0123456789abcdef01234567",
            false,
        ),
        (
            "rimz daemon host --workspace-id ws_0123456789abcdef01234567 -- claude remote-control",
            false,
        ),
    ];
    let results: Vec<_> = cases
        .iter()
        .map(|(command, _)| (*command, command_is_dashboard_stats(command)))
        .collect();
    let expected = cases.to_vec();
    assert_eq!(results, expected);
}

struct MockBackgroundMux {
    opened_views: std::sync::Mutex<Vec<String>>,
    custom_panes: std::sync::Mutex<Option<Vec<PaneRef>>>,
    closed_panes: std::sync::Mutex<Vec<PaneId>>,
    interleave_delay: Duration,
}

impl MockBackgroundMux {
    fn new(interleave_delay: Duration) -> Self {
        Self {
            opened_views: std::sync::Mutex::new(Vec::new()),
            custom_panes: std::sync::Mutex::new(None),
            closed_panes: std::sync::Mutex::new(Vec::new()),
            interleave_delay,
        }
    }

    fn with_views(views: &[&str]) -> Self {
        Self {
            opened_views: std::sync::Mutex::new(
                views.iter().map(|name| (*name).to_owned()).collect(),
            ),
            custom_panes: std::sync::Mutex::new(None),
            closed_panes: std::sync::Mutex::new(Vec::new()),
            interleave_delay: Duration::ZERO,
        }
    }

    fn with_panes(panes: Vec<PaneRef>) -> Self {
        Self {
            opened_views: std::sync::Mutex::new(Vec::new()),
            custom_panes: std::sync::Mutex::new(Some(panes)),
            closed_panes: std::sync::Mutex::new(Vec::new()),
            interleave_delay: Duration::ZERO,
        }
    }
}

impl MuxBackend for MockBackgroundMux {
    fn name(&self) -> MuxName {
        MuxName::Tmux
    }
    fn list_panes(&self, _opts: PaneListOptions) -> crate::mux::Result<PaneListing> {
        if let Some(panes) = self.custom_panes.lock().unwrap().as_ref() {
            return Ok(reopen_listing(panes.clone(), true));
        }
        let views = self.opened_views.lock().unwrap();
        let panes = views
            .iter()
            .enumerate()
            .map(|(idx, name)| {
                let cmd = if name == DASHBOARD_VIEW_NAME {
                    "rimz daemon content --workspace-id ws_0123456789abcdef01234567"
                } else {
                    "rimz codex app-server serve"
                };
                spawned_pane_with_id(&format!("%{}", idx + 2), cmd, Some(name))
            })
            .collect();
        Ok(reopen_listing(panes, true))
    }
    fn open_background_view(
        &self,
        opts: &BackgroundViewOptions,
    ) -> crate::mux::Result<BackgroundViewLaunch> {
        let already = self
            .opened_views
            .lock()
            .unwrap()
            .iter()
            .any(|name| name == &opts.view.name);
        if already {
            return Ok(BackgroundViewLaunch::AlreadyRunning);
        }
        if !self.interleave_delay.is_zero() {
            std::thread::sleep(self.interleave_delay);
        }
        self.opened_views
            .lock()
            .unwrap()
            .push(opts.view.name.clone());
        Ok(BackgroundViewLaunch::Launched)
    }
    fn split_pane(&self, _opts: SplitPaneOptions) -> crate::mux::Result<Option<PaneId>> {
        unreachable!()
    }
    fn open_tab(&self, _opts: &crate::mux::TabOptions) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn show_view(&self, _session: &str, _name: &str) -> crate::mux::Result<crate::mux::ViewShown> {
        unreachable!()
    }
    fn ensure_session(&self, _opts: &crate::mux::SessionOptions) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn attach_command(
        &self,
        _name: &str,
        _config: &crate::config::MultiplexerConfig,
    ) -> crate::mux::CommandSpec {
        unreachable!()
    }
    fn attach_existing_command(&self, _name: &str) -> crate::mux::CommandSpec {
        unreachable!()
    }
    fn attach_readonly_command(&self, _name: &str) -> crate::mux::CommandSpec {
        unreachable!()
    }
    fn detach(&self, _name: &str) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn kill_session(&self, _name: &str) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn list_sessions_within(&self, _timeout: Duration) -> crate::mux::Result<Vec<String>> {
        unreachable!()
    }
    fn pane_content_size(
        &self,
        _pane: &PaneId,
        _session: Option<&str>,
        _timeout: Duration,
    ) -> crate::mux::Result<Option<crate::mux::PaneContentSize>> {
        unreachable!()
    }
    fn append_companion_pane(
        &self,
        _opts: SplitPaneOptions,
    ) -> Result<crate::mux::CompanionPaneAppend, crate::mux::CompanionAppendErr> {
        unreachable!()
    }
    fn focus_pane(&self, _pane: &PaneId, _session: Option<&str>) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn toggle_fullscreen(&self, _pane: &PaneId, _session: Option<&str>) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn nudge_sidebar_width(
        &self,
        _session: &str,
        _pane: &PaneId,
        _current_cols: u16,
        _target_cols: u16,
    ) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn record_sidebar_width_default(&self, _session: &str, _cols: u16) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn capture_pane(
        &self,
        _pane: &PaneId,
        _session: &str,
        _lines: Option<u16>,
        _ansi: bool,
    ) -> crate::mux::Result<crate::mux::PaneCapture> {
        unreachable!()
    }
    fn send_keys(&self, _pane: &PaneId, _session: &str, _text: &str) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn send_key(
        &self,
        _pane: &PaneId,
        _session: &str,
        _key: crate::pane::keys::NamedKey,
    ) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn paste_text(&self, _pane: &PaneId, _session: &str, _text: &str) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn open_sidebar(
        &self,
        _opts: &SidebarPaneOptions,
        _background_views: &[DaemonView],
    ) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn reconcile_sidebars(
        &self,
        _opts: &SidebarPaneOptions,
        _live: &dyn crate::mux::SidebarLivenessSource,
        _scope: crate::mux::ReconcileScope,
    ) -> crate::mux::Result<crate::mux::SidebarRecovery> {
        unreachable!()
    }
    fn close_duplicate_sidebars(
        &self,
        _session_name: &str,
        _workspace_id: &WorkspaceId,
        _live: &dyn crate::mux::SidebarLivenessSource,
    ) -> crate::mux::Result<crate::mux::SidebarRecovery> {
        unreachable!()
    }
    fn confirm_resume_tabs(
        &self,
        _session: &str,
        _tabs: &[crate::mux::ResumeTab],
    ) -> Vec<Result<(), crate::mux::ResumeTabUnconfirmed>> {
        unreachable!()
    }
    fn rename_tab(
        &self,
        _session: &str,
        _anchor: &PaneId,
        _name: &str,
        _intent: crate::mux::tab_name::TabNameIntent,
    ) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn close_pane(&self, _session: &str, pane: &PaneId) -> crate::mux::Result<()> {
        self.closed_panes.lock().unwrap().push(pane.clone());
        if let Some(panes) = self.custom_panes.lock().unwrap().as_mut() {
            panes.retain(|existing| &existing.pane_id != pane);
        }
        Ok(())
    }
    fn close_tab_of_pane(&self, _session: &str, _pane: &PaneId) -> crate::mux::Result<()> {
        unreachable!()
    }
    fn version(&self) -> crate::mux::Result<String> {
        unreachable!()
    }
}

fn test_sidebar_options(dir: &Path, session: &str) -> SidebarPaneOptions {
    let workspace_id = WorkspaceId::from_project_root(dir);
    let state = StatePaths::under(workspace_id.clone(), dir).unwrap();
    let runtime = RuntimePaths::for_state_under(&state, dir);
    SidebarPaneOptions::for_recorded_room(
        &runtime,
        &workspace_id,
        session,
        dir,
        dir,
        &crate::config::MachineConfig::default(),
        PathBuf::from("/usr/bin/rimz"),
    )
}

#[test]
fn birth_open_and_auto_open_serialize_under_sidebar_reconcile_lock() {
    use std::sync::{Arc, Barrier};

    let dir = tempfile::tempdir().unwrap();
    let sidebar = test_sidebar_options(dir.path(), "rimz-race");
    let view = DaemonView {
        name: DAEMONS_VIEW_NAME.to_owned(),
        panes: vec![host(&["rimz", "codex", "app-server", "serve"])],
        lead: false,
    };
    let backend = Arc::new(MockBackgroundMux::new(Duration::from_millis(80)));
    let start = Arc::new(Barrier::new(2));

    std::thread::scope(|scope| {
        let backend_a = Arc::clone(&backend);
        let start_a = Arc::clone(&start);
        let sidebar_a = sidebar.clone();
        let view_a = view.clone();
        scope.spawn(move || {
            start_a.wait();
            let _ = open_background_view_for_birth(backend_a.as_ref(), &sidebar_a, &view_a);
        });

        let backend_b = Arc::clone(&backend);
        let start_b = Arc::clone(&start);
        let sidebar_b = sidebar.clone();
        let view_b = view.clone();
        scope.spawn(move || {
            start_b.wait();
            let _ = open_absent_view(backend_b.as_ref(), &sidebar_b, &view_b);
        });
    });

    let opened = backend.opened_views.lock().unwrap().clone();
    assert_eq!(
        opened,
        vec![DAEMONS_VIEW_NAME.to_owned()],
        "birth and tracker auto-open must serialize on the reconcile lock so only one rimzd view opens",
    );
}

#[test]
fn birth_opens_dashboard_even_when_sidebar_reconcile_lock_is_busy() {
    let dir = tempfile::tempdir().unwrap();
    let sidebar = test_sidebar_options(dir.path(), "rimz-busy-lock");
    let backend = MockBackgroundMux::new(Duration::ZERO);
    let lock = sidebar
        .runtime
        .sidebar_reconcile_lock(backend.name(), &sidebar.session_name);
    let _held =
        crate::disk::lock::WorkspaceLock::acquire_with_timeout(&lock, Duration::from_secs(1))
            .expect("hold sidebar reconcile lock");

    let launch = open_background_view_for_birth(&backend, &sidebar, &dashboard_view());
    assert!(
        matches!(launch, Some(Ok(BackgroundViewLaunch::Launched))),
        "dashboard birth must not wait on or skip for a busy sidebar reconcile lock: {launch:?}",
    );
    assert_eq!(
        backend.opened_views.lock().unwrap().clone(),
        vec![DASHBOARD_VIEW_NAME.to_owned()],
    );
}

#[test]
fn claude_global_config_change_invalidates_daemon_inputs_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let claude_home = dir.path().join("claude-work");
    std::fs::create_dir_all(&claude_home).unwrap();
    std::fs::write(claude_home.join("settings.json"), "{}\n").unwrap();
    let global_config = claude_home.join(".claude.json");
    std::fs::write(&global_config, "{}\n").unwrap();

    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let mut record: record::WorkspaceRecord = serde_json::from_value(serde_json::json!({
        "layout": crate::disk::paths::WORKSPACE_LAYOUT,
        "workspace_id": workspace_id, "session_name": "rimz-demo", "project_root": dir.path(),
        "updated_at": "2026-01-01T00:00:00Z"
    }))
    .unwrap();
    record.pins = crate::ids::RoomLogins::from([(
        crate::ids::AgentKind::new_unchecked("claude"),
        "work".parse().unwrap(),
    )]);
    let record_path = dir.path().join("workspace.json");
    std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    let machine: crate::config::MachineConfig = toml::from_str(&format!(
        "[remote_control]\nclaude = true\n[accounts.claude.work]\nhome = {:?}\n",
        claude_home
    ))
    .unwrap();

    let before = ResolvedDaemonInputs::read(&record, &record_path, &machine).stamp;
    std::fs::write(
        &global_config,
        "{\"remoteDialogSeen\":true,\"projects\":{\"/repo\":{\"hasTrustDialogAccepted\":true}}}\n",
    )
    .unwrap();
    let after = ResolvedDaemonInputs::read(&record, &record_path, &machine).stamp;
    assert_ne!(
        before, after,
        "editing Claude's global config (.claude.json) must invalidate DaemonViewInputsStamp"
    );
}

#[test]
fn reopen_daemons_skips_codex_broker_when_config_or_codex_account_is_unresolvable() {
    let dir = tempfile::tempdir().unwrap();
    let sidebar = test_sidebar_options(dir.path(), "rimz-codex-gate");
    let state = StatePaths::for_workspace(sidebar.workspace_id.clone()).unwrap();
    state.ensure_dirs().unwrap();
    let mut record: record::WorkspaceRecord = serde_json::from_value(serde_json::json!({
        "layout": crate::disk::paths::WORKSPACE_LAYOUT,
        "workspace_id": sidebar.workspace_id,
        "session_name": sidebar.session_name,
        "project_root": dir.path(),
        "updated_at": "2026-01-01T00:00:00Z"
    }))
    .unwrap();
    std::fs::write(
        &state.workspace_record,
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let mut broken_machine = crate::config::MachineConfig::default();
    broken_machine.notices.unreadable_files.insert(
        crate::config::MachineConfig::config_path(),
        "broken TOML".to_owned(),
    );
    let backend = MockBackgroundMux::new(Duration::ZERO);
    let broken_outcome = reopen_daemon_view_for(
        &backend,
        &sidebar,
        ReopenTarget::Daemons,
        true,
        || Some((record.clone(), PathBuf::from("/usr/bin/rimz"))),
        &broken_machine,
    );
    assert_eq!(
        broken_outcome,
        ReopenOutcome::NoDaemons,
        "broken config.toml must not schedule a doomed Codex broker"
    );
    assert!(backend.opened_views.lock().unwrap().is_empty());

    record.pins = crate::ids::RoomLogins::from([(
        crate::ids::AgentKind::new_unchecked("codex"),
        "gone".parse().unwrap(),
    )]);
    std::fs::write(
        &state.workspace_record,
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let valid_machine = crate::config::MachineConfig::default();
    let backend = MockBackgroundMux::new(Duration::ZERO);
    let gone_outcome = reopen_daemon_view_for(
        &backend,
        &sidebar,
        ReopenTarget::Daemons,
        true,
        || Some((record.clone(), PathBuf::from("/usr/bin/rimz"))),
        &valid_machine,
    );
    assert_eq!(
        gone_outcome,
        ReopenOutcome::NoDaemons,
        "missing Codex account pin must not schedule a doomed Codex broker"
    );
    assert!(backend.opened_views.lock().unwrap().is_empty());

    record.pins = crate::ids::RoomLogins::from([(
        crate::ids::AgentKind::new_unchecked("codex"),
        "default".parse().unwrap(),
    )]);
    std::fs::write(
        &state.workspace_record,
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let backend = MockBackgroundMux::new(Duration::ZERO);
    let pinned_default_outcome = reopen_daemon_view_for(
        &backend,
        &sidebar,
        ReopenTarget::Daemons,
        true,
        || Some((record.clone(), PathBuf::from("/usr/bin/rimz"))),
        &broken_machine,
    );
    assert_eq!(
        pinned_default_outcome,
        ReopenOutcome::Reopened,
        "an explicit default Codex pin stays resolvable even when config.toml is unreadable"
    );
    assert_eq!(
        backend.opened_views.lock().unwrap().clone(),
        vec![DAEMONS_VIEW_NAME.to_owned()]
    );
}

#[test]
fn resolved_inputs_and_sync_gate_codex_broker_on_room_account() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let workspace_id = WorkspaceId::from_project_root(&project);
    let state = StatePaths::for_project_root(&project).unwrap();
    state.ensure_dirs().unwrap();
    let mut record: record::WorkspaceRecord = serde_json::from_value(serde_json::json!({
        "layout": crate::disk::paths::WORKSPACE_LAYOUT,
        "workspace_id": workspace_id,
        "session_name": "rimz-sync-codex",
        "project_root": project,
        "updated_at": "2026-01-01T00:00:00Z"
    }))
    .unwrap();
    record.pins = crate::ids::RoomLogins::from([(
        crate::ids::AgentKind::new_unchecked("codex"),
        "gone".parse().unwrap(),
    )]);
    std::fs::write(
        &state.workspace_record,
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let machine = crate::config::MachineConfig::default();

    let codex_bin = Some(PathBuf::from("/usr/bin/codex"));
    let bad_inputs = ResolvedDaemonInputs::read_with_codex_bin(
        &record,
        &state.workspace_record,
        &machine,
        codex_bin.clone(),
    );
    assert!(!bad_inputs.codex_present);
    assert!(bad_inputs.stamp.codex_bin.is_none());

    let backend = MockBackgroundMux::new(Duration::ZERO);
    let known = crate::workspace::KnownWorkspace {
        workspace_id: workspace_id.clone(),
        dir_name: state.dir_name.clone(),
        project_root: project.clone(),
        session_name: "rimz-sync-codex".to_owned(),
        rimz_bin: None,
        updated_at: record.updated_at,
    };
    sync_daemons_with_codex_bin(&backend, &known, &machine, true).unwrap();
    assert!(
        backend.opened_views.lock().unwrap().is_empty(),
        "sync_daemons must not open rimzd when Codex account is unresolvable"
    );

    record.pins.clear();
    std::fs::write(
        &state.workspace_record,
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let good_inputs = ResolvedDaemonInputs::read_with_codex_bin(
        &record,
        &state.workspace_record,
        &machine,
        codex_bin,
    );
    assert!(good_inputs.codex_present);
    assert!(good_inputs.stamp.codex_bin.is_some());
    assert_ne!(
        bad_inputs.stamp, good_inputs.stamp,
        "fixing the Codex account pin must invalidate DaemonViewInputsStamp"
    );
}

#[test]
fn repair_daemon_view_on_birth_preserves_live_claude_when_blocked_in_rimzd() {
    let dir = tempfile::tempdir().unwrap();
    let sidebar = test_sidebar_options(dir.path(), "rimz-preserve-claude");
    let broker_pane = spawned_pane_with_id("%2", "rimz codex app-server serve", Some("rimzd"));
    let claude_pane = spawned_pane_with_id(
        "%3",
        "rimz daemon host --workspace-id ws -- claude remote-control --spawn worktree",
        Some("rimzd"),
    );
    let claude_id = claude_pane.pane_id.clone();
    let codex_only = DaemonView {
        name: DAEMONS_VIEW_NAME.to_owned(),
        panes: vec![host(&["rimz", "codex", "app-server", "serve"])],
        lead: false,
    };

    let with_codex = MockBackgroundMux::with_panes(vec![broker_pane.clone(), claude_pane.clone()]);
    assert_eq!(
        repair_daemon_view_on_birth(&with_codex, &sidebar, Some(&codex_only), true),
        RepairOutcome::Converged,
    );
    assert!(with_codex.closed_panes.lock().unwrap().is_empty());

    assert_eq!(
        repair_daemon_view_on_birth(&with_codex, &sidebar, Some(&codex_only), false),
        RepairOutcome::Converged,
    );
    assert_eq!(
        *with_codex.closed_panes.lock().unwrap(),
        vec![claude_id.clone()]
    );

    let claude_only = MockBackgroundMux::with_panes(vec![claude_pane]);
    assert_eq!(
        repair_daemon_view_on_birth(&claude_only, &sidebar, None, true),
        RepairOutcome::Converged,
    );
    assert!(claude_only.closed_panes.lock().unwrap().is_empty());

    assert_eq!(
        repair_daemon_view_on_birth(&claude_only, &sidebar, None, false),
        RepairOutcome::Converged,
    );
    assert_eq!(*claude_only.closed_panes.lock().unwrap(), vec![claude_id]);
}

#[test]
fn daemon_repair_tracker_observes_config_write_within_stamp_ttl() {
    if std::env::var_os("RIMZ_TEST_TRACKER_FRESH_CORE_HOME").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "daemon_view::tests::daemon_repair_tracker_observes_config_write_within_stamp_ttl",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path())
            .env("RIMZ_TEST_TRACKER_FRESH_CORE_HOME", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let config_path = crate::config::MachineConfig::config_path();
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    std::fs::write(&config_path, "[remote_control]\nclaude = false\n").unwrap();

    let env = std::collections::BTreeMap::from([
        ("HOME".to_owned(), dir.path().display().to_string()),
        ("PATH".to_owned(), String::new()),
    ]);

    crate::utils::env::with_frame(env, project.clone(), || {
        let workspace_id = WorkspaceId::from_project_root(&project);
        let state = StatePaths::for_project_root(&project).unwrap();
        state.ensure_dirs().unwrap();
        let record: record::WorkspaceRecord = serde_json::from_value(serde_json::json!({
            "layout": crate::disk::paths::WORKSPACE_LAYOUT,
            "workspace_id": workspace_id,
            "session_name": "rimz-ttl-race",
            "project_root": project,
            "updated_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        std::fs::write(
            &state.workspace_record,
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();

        let _ = crate::config::MachineConfig::load_lenient();
        let backend = MockBackgroundMux::with_panes(Vec::new());
        let now_ms = crate::utils::time::unix_now_ms();
        let frame = crate::sidebar::frame::assemble_frame(
            vec![pane(Some("zsh"), Some("work"))],
            now_ms,
            "rimz-ttl-race".to_owned(),
        );
        let mut tracker = DaemonRepairTracker::new(workspace_id, "rimz-ttl-race".to_owned());
        tracker.maintain(&backend, Some(&frame));
        let gen_before = tracker
            .cached
            .as_ref()
            .expect("tracker cached initial stamp")
            .0
            .config_generation;

        std::fs::write(&config_path, "[remote_control]\nclaude = true\n").unwrap();
        tracker.maintain(&backend, Some(&frame));
        let gen_after = tracker
            .cached
            .as_ref()
            .expect("tracker cached updated stamp")
            .0
            .config_generation;
        assert_ne!(
            gen_after, gen_before,
            "DaemonRepairTracker::maintain must observe out-of-process config.toml edits within CONFIG_STAMP_TTL"
        );
    });
}
