use super::*;
use crate::agents::runtime_control::{RuntimeControlIssue, RuntimeControlReadiness};
use crate::config::DaemonConfig;
use crate::ids::MuxName;
use std::path::PathBuf;

fn reopen_record(build: &str) -> record::WorkspaceRecord {
    serde_json::from_value(serde_json::json!({
        "layout": 2,
        "workspace_id": "ws_0123456789abcdef01234567",
        "session_name": "room",
        "project_root": "/project",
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
fn explicit_reopen_opens_only_an_authoritatively_closed_view() {
    use crate::mux::BackgroundViewLaunch;
    let resolve = || Some((reopen_record("current"), PathBuf::from("/build/rimz")));
    let prepare =
        |_: &record::WorkspaceRecord| Some(crate::remote_control::ReadinessSnapshot::disabled());
    let mut opens = 0;
    assert_eq!(
        reopen_daemon_view_with(
            || Ok(reopen_listing(Vec::new(), true)),
            resolve,
            prepare,
            |_, _, _| {
                opens += 1;
                Ok(BackgroundViewLaunch::Launched)
            },
        ),
        ReopenOutcome::Reopened,
        "explicit repair must reopen a wholly closed view",
    );
    assert_eq!(opens, 1);
    for mut current in [
        Ok(reopen_listing(vec![pane(None, Some(VIEW_NAME))], true)),
        Ok(reopen_listing(Vec::new(), false)),
        Err(crate::mux::MuxErr::NoSessionToAddress),
    ] {
        assert_eq!(
            reopen_daemon_view_with(
                || std::mem::replace(&mut current, Ok(reopen_listing(Vec::new(), false))),
                resolve,
                prepare,
                |_, _, _| panic!("must not open a present or unknown view"),
            ),
            ReopenOutcome::None,
        );
    }
    assert_eq!(
        reopen_daemon_view_with(
            || Ok(reopen_listing(Vec::new(), true)),
            resolve,
            prepare,
            |_, _, _| Err(crate::mux::MuxErr::NoSessionToAddress),
        ),
        ReopenOutcome::Failed,
    );
    assert_eq!(
        reopen_daemon_view_with(
            || Ok(reopen_listing(Vec::new(), true)),
            resolve,
            prepare,
            |_, _, _| Ok(BackgroundViewLaunch::AlreadyRunning),
        ),
        ReopenOutcome::None,
    );
    assert_eq!(
        reopen_daemon_view_with(
            || Ok(reopen_listing(Vec::new(), true)),
            resolve,
            prepare,
            |_, _, _| Ok(BackgroundViewLaunch::Deferred),
        ),
        ReopenOutcome::Deferred,
    );
}

#[test]
fn explicit_reopen_refreshes_its_record_and_binary_after_readiness() {
    use std::cell::Cell;

    let ready = Cell::new(false);
    let mut opened = None;
    let outcome = reopen_daemon_view_with(
        || Ok(reopen_listing(Vec::new(), true)),
        || {
            let build = if ready.get() { "new" } else { "old" };
            Some((
                reopen_record(build),
                PathBuf::from(format!("/{build}/rimz")),
            ))
        },
        |record| {
            assert_eq!(record.rimz_build.as_deref(), Some("old"));
            ready.set(true);
            Some(crate::remote_control::ReadinessSnapshot::disabled())
        },
        |record, binary, _| {
            opened = Some((record.rimz_build.clone(), binary.to_path_buf()));
            Ok(crate::mux::BackgroundViewLaunch::Launched)
        },
    );
    assert_eq!(outcome, ReopenOutcome::Reopened);
    assert_eq!(
        opened,
        Some((Some("new".into()), PathBuf::from("/new/rimz")))
    );
}

#[test]
fn explicit_reopen_refuses_inputs_that_become_unavailable_during_readiness() {
    let ready = std::cell::Cell::new(false);
    assert_eq!(
        reopen_daemon_view_with(
            || Ok(reopen_listing(Vec::new(), true)),
            || (!ready.get()).then(|| (reopen_record("old"), PathBuf::from("/old/rimz"))),
            |_| {
                ready.set(true);
                Some(crate::remote_control::ReadinessSnapshot::disabled())
            },
            |_, _, _| Ok(crate::mux::BackgroundViewLaunch::Launched),
        ),
        ReopenOutcome::Failed,
    );
}

#[test]
#[cfg(target_os = "linux")]
fn recorded_surplus_pane_is_awake_when_close_runs() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(id, dir.path()).unwrap();
    let uid = nix::unistd::Uid::current().as_raw();
    let scope = dir.path().join(format!(
        "user.slice/user-{uid}.slice/user@{uid}.service/app.slice/rimz-agent-test.scope"
    ));
    std::fs::create_dir_all(&scope).unwrap();
    std::fs::write(scope.join("cgroup.freeze"), "1").unwrap();
    let pane: PaneId = "tmux:%3".parse().unwrap();
    crate::store::hibernate::record(
        &paths,
        crate::store::hibernate::Entry {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            agent_id: "test".into(),
            pane_id: pane.clone(),
            scope: scope.clone(),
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
        },
    )
    .unwrap();
    assert!(close_surplus_panes_with(
        &paths,
        std::slice::from_ref(&pane),
        |pane| {
            crate::harness::hibernate::thaw_pane_in(&paths, pane, dir.path()).unwrap();
            true
        },
        |_| {
            assert_eq!(
                std::fs::read_to_string(scope.join("cgroup.freeze")).unwrap(),
                "0"
            );
            assert!(crate::store::hibernate::read(&paths).is_empty());
            true
        }
    ));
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

fn daemon_view() -> DaemonView {
    DaemonView {
        name: VIEW_NAME.to_owned(),
        content: vec![host(&["rimz", "daemon", "content", "--slot", "0"])],
        hosts: vec![
            host(&["rimz", "codex", "app-server", "serve"]),
            host(&["claude", "remote-control", "--spawn", "worktree"]),
        ],
        loop_panel: host(&["rimz", "loop", "watch", "--hold"]),
    }
}

#[test]
fn effective_view_keeps_a_healthy_host_when_its_sibling_account_fails() {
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
    let view = effective_daemon_view(
        &workspace_id,
        "rimz-demo",
        &record,
        &machine,
        Path::new("/bin/rimz"),
        &readiness,
        false,
    );
    assert!(
        view.hosts
            .iter()
            .any(|host| host_marker(host) == Some(ManagedPaneMarker::ClaudeRemoteControl)),
        "a failed codex account must not close the healthy Claude host"
    );
    assert!(
        ResolvedDaemonInputs::read(&record, &record_path, &machine)
            .stamp
            .claude_settings
            .is_some()
    );

    record.pins = crate::ids::RoomLogins::from([(
        crate::ids::AgentKind::new_unchecked("claude"),
        "gone".parse().unwrap(),
    )]);
    std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(
        ResolvedDaemonInputs::read(&record, &record_path, &machine)
            .stamp
            .claude_settings
            .is_none(),
        "a failed Claude account must not stamp ambient settings"
    );
}

#[test]
fn daemon_view_spec_orders_the_ungated_broker_then_claude() {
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
        daemon_view_spec(DaemonViewSpecParams {
            claude_host_argv: remote_control.claude_host_argv(),
            daemon: &DaemonConfig::default(),
            rimz_bin,
            workspace_id: &workspace_id,
            session_name: "rimz-demo",
            project_root,
            worktree_root,
            codex_present,
        })
    };

    assert!(
        spec(RuntimeControlReadiness::Disabled, false)
            .hosts
            .is_empty()
    );
    let codex = spec(RuntimeControlReadiness::Disabled, true);
    assert_eq!(codex.hosts.len(), 1);
    assert_eq!(codex.hosts[0].argv[0], "/usr/bin/rimz");
    assert!(codex.hosts[0].argv.iter().any(|arg| arg == "app-server"));
    assert_eq!(codex.hosts[0].cwd, worktree_root);

    assert!(
        spec(
            RuntimeControlReadiness::Uninstalled(RuntimeControlIssue::new(
                "claude",
                "uninstalled",
                crate::blocker::Blocker::new("Claude is not installed"),
            )),
            false,
        )
        .hosts
        .is_empty()
    );
    let claude = spec(ready(), false);
    assert_eq!(claude.hosts.len(), 1);
    let mut wrapped = vec![
        "/usr/bin/rimz".to_owned(),
        "daemon".to_owned(),
        "host".to_owned(),
        "--workspace-id".to_owned(),
        workspace_id.to_string(),
        "--".to_owned(),
    ];
    wrapped.extend(claude_argv.clone());
    assert_eq!(claude.hosts[0].argv, wrapped);
    assert_eq!(claude.hosts[0].cwd, project_root);

    let pair = spec(ready(), true);
    assert_eq!(pair.hosts.len(), 2);
    assert!(pair.hosts[0].argv.iter().any(|arg| arg == "app-server"));
    assert_eq!(pair.hosts[1].argv, wrapped);
}

#[test]
fn content_supervisors_carry_the_workspace_identity() {
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let view = daemon_view_spec(DaemonViewSpecParams {
        claude_host_argv: None,
        daemon: &DaemonConfig::default(),
        rimz_bin: Path::new("/usr/bin/rimz"),
        workspace_id: &workspace_id,
        session_name: "rimz-demo",
        project_root: Path::new("/proj"),
        worktree_root: Path::new("/proj/wt"),
        codex_present: false,
    });
    for pane in view.content {
        assert!(
            pane.argv
                .windows(2)
                .any(|args| args == ["--workspace-id", workspace_id.as_str()]),
            "content supervisor lacks its workspace: {:?}",
            pane.argv
        );
    }
}

#[test]
fn daemon_view_spec_keeps_content_and_loop_panel_without_hosts() {
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").expect("valid id");
    let view = daemon_view_spec(DaemonViewSpecParams {
        claude_host_argv: None,
        daemon: &DaemonConfig::default(),
        rimz_bin: Path::new("/usr/bin/rimz"),
        workspace_id: &workspace_id,
        session_name: "rimz-demo",
        project_root: Path::new("/proj"),
        worktree_root: Path::new("/proj/wt"),
        codex_present: false,
    });

    assert_eq!(view.name, VIEW_NAME);
    assert!(view.hosts.is_empty());
    assert_eq!(
        view.content,
        vec![content_supervisor_pane(
            0,
            Path::new("/usr/bin/rimz"),
            Path::new("/proj/wt"),
            &workspace_id,
        )]
    );
    assert_eq!(
        view.loop_panel,
        loop_panel(Path::new("/usr/bin/rimz"), Path::new("/proj/wt"))
    );
}

#[test]
fn planner_chains_an_empty_runtime_column_in_spec_order() {
    let view = daemon_view();
    let mut panes = vec![
        pane_with_id(
            "%1",
            Some(crate::pane::SIDEBAR_CHROME_TITLE),
            Some(VIEW_NAME),
        ),
        spawned_pane_with_id(
            "%2",
            "rimz daemon content --slot 0 --worktree-root /repo",
            Some(VIEW_NAME),
        ),
    ];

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
    assert_eq!(anchor_pane_id.raw(), "%2");
    assert_eq!(direction, SplitDirection::Right);
    panes.push(spawned_pane_with_id(
        "%3",
        &broker.argv.join(" "),
        Some(VIEW_NAME),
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
    assert_eq!(anchor_pane_id.raw(), "%3");
    assert_eq!(direction, SplitDirection::Down);
    panes.push(spawned_pane_with_id(
        "%4",
        &claude.argv.join(" "),
        Some(VIEW_NAME),
    ));

    let RepairStep::Spawn {
        pane: panel,
        anchor_pane_id,
        direction,
    } = next_repair_step(&panes, &view)
    else {
        panic!("loop-panel spawn")
    };
    assert_eq!(host_marker(&panel), Some(ManagedPaneMarker::LoopPanel));
    assert_eq!(anchor_pane_id.raw(), "%4");
    assert_eq!(direction, SplitDirection::Down);
}

#[test]
fn planner_places_missing_claude_after_the_preceding_broker() {
    let view = daemon_view();
    let panes = [
        spawned_pane_with_id("%2", "rimz daemon content --slot 0", Some(VIEW_NAME)),
        spawned_pane_with_id("%3", "rimz codex app-server serve", Some(VIEW_NAME)),
        spawned_pane_with_id("%5", "rimz loop watch --hold", Some(VIEW_NAME)),
    ];

    let RepairStep::Spawn {
        pane,
        anchor_pane_id,
        direction,
    } = next_repair_step(&panes, &view)
    else {
        panic!("Claude spawn")
    };
    assert_eq!(
        host_marker(&pane),
        Some(ManagedPaneMarker::ClaudeRemoteControl)
    );
    assert_eq!(anchor_pane_id.raw(), "%3");
    assert_eq!(direction, SplitDirection::Down);
}

#[test]
fn planner_creates_the_content_column_from_the_sidebar() {
    let view = daemon_view();
    let sidebar = pane_with_id(
        "%1",
        Some(crate::pane::SIDEBAR_CHROME_TITLE),
        Some(VIEW_NAME),
    );
    let RepairStep::Spawn {
        pane,
        anchor_pane_id,
        direction,
    } = next_repair_step(std::slice::from_ref(&sidebar), &view)
    else {
        panic!("content spawn")
    };

    assert_eq!(host_marker(&pane), Some(ManagedPaneMarker::ContentSlot(0)));
    assert_eq!(anchor_pane_id, sidebar.pane_id);
    assert_eq!(direction, SplitDirection::Right);
}

#[test]
fn planner_treats_a_closed_view_as_deliberate() {
    assert_eq!(next_repair_step(&[], &daemon_view()), RepairStep::Done);
    let outside = pane(Some("zsh"), Some("work"));
    assert_eq!(
        next_repair_step(std::slice::from_ref(&outside), &daemon_view()),
        RepairStep::Done
    );
}

#[test]
fn managed_pane_reconciliation_diffs_the_daemon_view_spec() {
    let present = [
        spawned_pane(
            "rimz daemon content --slot 0 --worktree-root /repo",
            Some(VIEW_NAME),
        ),
        spawned_pane("rimz codex app-server serve", Some(VIEW_NAME)),
        spawned_pane("rimz loop watch --hold", Some(VIEW_NAME)),
        pane(Some("user shell"), Some(VIEW_NAME)),
        spawned_pane("claude remote-control --spawn worktree", Some("work")),
    ];

    let missing = managed_pane_reconciliation(&daemon_view(), &present)
        .spawn
        .into_iter()
        .map(|host| host.argv.join(" "))
        .collect::<Vec<_>>();
    assert_eq!(missing, vec!["claude remote-control --spawn worktree"]);
}

#[test]
fn title_identity_prevents_respawn_after_foreground_command_churn() {
    let mut daemon_host = pane_with_id("%9", Some("claude-sdk"), Some(VIEW_NAME));
    daemon_host.title = Some("claude remote-control --spawn worktree".to_owned());
    let reconciliation = managed_pane_reconciliation(&daemon_view(), &[daemon_host]);

    assert!(
        !reconciliation
            .spawn
            .iter()
            .any(|host| { host_marker(host) == Some(ManagedPaneMarker::ClaudeRemoteControl) })
    );
}

#[test]
fn title_identity_matches_content_supervisor_after_child_churn() {
    let mut content = pane_with_id("%8", Some("rimz stats --refresh --hold"), Some(VIEW_NAME));
    content.title = Some("rimz daemon content --slot 0".to_owned());
    let reconciliation = managed_pane_reconciliation(&daemon_view(), &[content]);

    assert!(
        !reconciliation
            .spawn
            .iter()
            .any(|host| { host_marker(host) == Some(ManagedPaneMarker::ContentSlot(0)) })
    );
}

#[test]
fn reconciliation_closes_surplus_managed_panes_but_keeps_the_oldest() {
    let panes = [
        spawned_pane_with_id(
            "%9",
            "claude remote-control --spawn worktree",
            Some(VIEW_NAME),
        ),
        spawned_pane_with_id(
            "%7",
            "claude remote-control --spawn worktree",
            Some(VIEW_NAME),
        ),
        spawned_pane_with_id(
            "%3",
            "claude remote-control --spawn worktree",
            Some(VIEW_NAME),
        ),
    ];

    assert_eq!(
        managed_pane_reconciliation(&daemon_view(), &panes).close,
        vec![
            PaneId::from_parts(MuxName::Tmux, "%7"),
            PaneId::from_parts(MuxName::Tmux, "%9"),
        ]
    );
}

#[test]
fn disabled_claude_host_selection_uses_title_and_stays_in_the_daemon_view() {
    let mut daemon_host = pane_with_id("%4", Some("claude-sdk"), Some(VIEW_NAME));
    daemon_host.title = Some("claude remote-control --spawn worktree".to_owned());
    let daemon_host_id = daemon_host.pane_id.clone();
    let mut working_host = pane_with_id("%5", Some("claude-sdk"), Some("work"));
    working_host.title = Some("claude remote-control --spawn worktree".to_owned());
    let user_pane = spawned_pane("nvim remote-control.md", Some(VIEW_NAME));
    let panes = [daemon_host, working_host, user_pane];

    let mut disabled = daemon_view();
    disabled
        .hosts
        .retain(|host| host_marker(host) != Some(ManagedPaneMarker::ClaudeRemoteControl));
    assert_eq!(
        managed_pane_reconciliation(&disabled, &panes).close,
        vec![daemon_host_id]
    );
    assert!(
        managed_pane_reconciliation(&daemon_view(), &panes)
            .close
            .is_empty()
    );
}

#[test]
fn find_loop_panel_prefers_the_oldest_managed_pane() {
    let older = spawned_pane_with_id("%2", "rimz loop watch --hold", Some(VIEW_NAME));
    let newer = spawned_pane_with_id("%8", "rimz loop watch --hold", Some(VIEW_NAME));
    assert_eq!(find_loop_panel(&[newer, older.clone()]), Some(&older));
}

#[test]
fn claude_host_presence_requires_the_managed_pane_marker() {
    let managed = spawned_pane("claude remote-control --spawn worktree", Some(VIEW_NAME));
    let user_session = spawned_pane("claude", Some("work"));
    let mut managed_after_churn = pane(Some("claude-sdk"), Some(VIEW_NAME));
    managed_after_churn.title = Some("claude remote-control --spawn worktree".to_owned());

    assert!(claude_host_present(&[managed, user_session.clone()]));
    assert!(claude_host_present(&[managed_after_churn]));
    assert!(!claude_host_present(&[user_session]));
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
                command_matches_marker(command, &ManagedPaneMarker::LoopPanel),
                claude_host_present(&[spawned_pane(command, Some(VIEW_NAME))]),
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

fn healthy_daemon_frame(now_ms: u64, mux: MuxName) -> crate::sidebar::frame::PaneFrame {
    let mut panes = vec![
        spawned_pane_with_id("%2", "rimz daemon content --slot 0", Some(VIEW_NAME)),
        spawned_pane_with_id("%3", "rimz codex app-server serve", Some(VIEW_NAME)),
        spawned_pane_with_id(
            "%4",
            "claude remote-control --spawn worktree",
            Some(VIEW_NAME),
        ),
        spawned_pane_with_id("%5", "rimz loop watch --hold", Some(VIEW_NAME)),
    ];
    for (index, pane) in panes.iter_mut().enumerate() {
        pane.pane_id = PaneId::from_parts(mux, format!("{}", index + 2));
        pane.session_name = "rimz-demo".to_owned();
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
        claude_settings: Some(StampedPath::of(&root.join("settings.json"))),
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
        effective_daemon_view(
            &workspace_id,
            "rimz-demo",
            record,
            &machine,
            Path::new("/bin/rimz"),
            &readiness,
            false,
        )
    };

    assert!(
        view_for(&record)
            .hosts
            .iter()
            .any(|host| host_marker(host) == Some(ManagedPaneMarker::ClaudeRemoteControl))
    );
    record.remote_control_off = BTreeSet::from([crate::ids::AgentKind::new_unchecked("claude")]);
    assert!(view_for(&record).hosts.is_empty());
}

#[test]
fn daemon_tracker_skips_stable_healthy_frames_and_retries_failures() {
    use std::cell::Cell;

    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap();
    let mut tracker = DaemonRepairTracker::new(workspace_id, "rimz-demo".to_owned());
    let now_ms = crate::utils::time::unix_now_ms();
    let healthy = healthy_daemon_frame(now_ms, MuxName::Tmux);
    let builds = Cell::new(0);
    let repairs = Cell::new(0);
    let stamp = tracker_stamp(dir.path(), 1);

    tracker.maintain_with(
        stamp.clone(),
        Some(&healthy),
        now_ms,
        || {
            builds.set(builds.get() + 1);
            Some(daemon_view())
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
            Some(daemon_view())
        },
        |_| {
            repairs.set(repairs.get() + 1);
            RepairOutcome::Converged
        },
    );
    assert_eq!((builds.get(), repairs.get()), (1, 1));
    assert_eq!(crate::proc::testkit::spawn_count(), spawns);

    let mut changed = healthy.clone();
    let mut shell = pane_with_id("%20", Some("zsh"), Some(VIEW_NAME));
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
            Some(daemon_view())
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

mod shape {
    use super::*;
    use crate::mux::{PaneRect, ViewGeometry};

    const CONTENT: &str = "rimz daemon content --slot 0";
    const HOST: &str = "rimz codex app-server serve";
    const LOOP: &str = "rimz loop watch --hold";

    fn fixture(cells: &[(&str, u64, u64, u64, u64)], gap: u64) -> (Vec<PaneRef>, ViewGeometry) {
        let mut panes = Vec::new();
        let mut rectangles = Vec::new();
        for (index, &(command, x, y, cols, rows)) in cells.iter().enumerate() {
            let mut pane = spawned_pane_with_id(&format!("%{index}"), command, Some(VIEW_NAME));
            pane.command = Some("foreground-child".to_owned());
            rectangles.push(PaneRect {
                pane_id: pane.pane_id.clone(),
                x,
                y,
                cols,
                rows,
            });
            panes.push(pane);
        }
        (
            panes,
            ViewGeometry {
                panes: rectangles,
                gap,
            },
        )
    }

    fn eddie(gap: u64) -> (Vec<PaneRef>, ViewGeometry) {
        fixture(
            &[
                ("zsh", 0, 0, 64, 76),
                (CONTENT, 64 + gap, 0, 127, 38),
                (HOST, 191 + 2 * gap, 0, 64, 38),
                (LOOP, 64 + gap, 38 + gap, 191 + gap, 38 - gap),
            ],
            gap,
        )
    }

    #[test]
    fn healthy_columns_allow_foreign_rows_and_missing_members_but_require_rectangles() {
        for gap in [0, 1] {
            let (mut panes, mut geometry) = fixture(
                &[
                    ("zsh", 0, 0, 64, 76),
                    (CONTENT, 64 + gap, 0, 127, 38),
                    ("user-shell", 64 + gap, 38 + gap, 127, 38 - gap),
                    (HOST, 191 + 2 * gap, 0, 64, 38),
                    (LOOP, 191 + 2 * gap, 38 + gap, 64, 38 - gap),
                ],
                gap,
            );
            assert_eq!(
                judge_daemon_shape(&panes, Some(&geometry)),
                DaemonShape::Healthy
            );
            panes.remove(4);
            assert_eq!(
                judge_daemon_shape(&panes, Some(&geometry)),
                DaemonShape::Healthy
            );
            geometry.panes.remove(3);
            assert_eq!(
                judge_daemon_shape(&panes, Some(&geometry)),
                DaemonShape::Unjudged
            );
            assert_eq!(judge_daemon_shape(&panes, None), DaemonShape::Unjudged);
        }
    }

    #[test]
    fn spanning_loop_is_repairable_and_its_close_and_respawn_reach_a_fixpoint() {
        for gap in [0, 1] {
            let (panes, geometry) = eddie(gap);
            assert_eq!(
                judge_daemon_shape(&panes, Some(&geometry)),
                DaemonShape::Repairable {
                    faults: vec![
                        DaemonShapeFault::ContentNotFullHeight,
                        DaemonShapeFault::RuntimeSplit
                    ],
                }
            );
            let mut repaired = geometry.clone();
            repaired.panes[1].rows = 76;
            repaired.panes[3].x = repaired.panes[2].x;
            repaired.panes[3].cols = repaired.panes[2].cols;
            assert_eq!(
                judge_daemon_shape(&panes, Some(&repaired)),
                DaemonShape::Healthy
            );
        }
    }

    #[test]
    fn other_shapes_are_report_only_in_fault_order() {
        let cases = [
            (
                vec![
                    (CONTENT, 0, 0, 80, 20),
                    (LOOP, 0, 20, 80, 20),
                    (HOST, 80, 0, 40, 40),
                ],
                vec![
                    DaemonShapeFault::ContentNotFullHeight,
                    DaemonShapeFault::RuntimeSplit,
                ],
            ),
            (
                vec![(CONTENT, 0, 0, 80, 20), (LOOP, 0, 20, 80, 20)],
                vec![
                    DaemonShapeFault::ContentNotFullHeight,
                    DaemonShapeFault::RuntimeNotFullHeight,
                    DaemonShapeFault::RuntimeLeftOfContent,
                ],
            ),
            (
                vec![
                    (CONTENT, 0, 0, 80, 40),
                    (HOST, 80, 0, 40, 40),
                    (LOOP, 120, 0, 40, 40),
                ],
                vec![DaemonShapeFault::RuntimeSplit],
            ),
            (
                vec![
                    (CONTENT, 0, 0, 80, 40),
                    (HOST, 80, 0, 40, 20),
                    ("zsh", 80, 20, 20, 20),
                    ("zsh", 100, 20, 20, 20),
                ],
                vec![DaemonShapeFault::RuntimeNotFullHeight],
            ),
            (
                vec![
                    (CONTENT, 80, 0, 80, 40),
                    (HOST, 0, 0, 80, 20),
                    (LOOP, 0, 20, 80, 20),
                ],
                vec![DaemonShapeFault::RuntimeLeftOfContent],
            ),
            (
                vec![
                    (CONTENT, 0, 0, 80, 20),
                    ("rimz daemon content --slot 1", 80, 0, 40, 40),
                    (LOOP, 0, 20, 80, 20),
                ],
                vec![
                    DaemonShapeFault::ContentSplit,
                    DaemonShapeFault::RuntimeNotFullHeight,
                ],
            ),
        ];
        for (cells, faults) in cases {
            let (panes, geometry) = fixture(&cells, 0);
            assert_eq!(
                judge_daemon_shape(&panes, Some(&geometry)),
                DaemonShape::Misshapen { faults }
            );
        }
        let (mut panes, mut geometry) = eddie(0);
        geometry.panes[0].rows = 38;
        let shell = pane_with_id("%9", Some("zsh"), Some(VIEW_NAME));
        geometry.panes.push(PaneRect {
            pane_id: shell.pane_id.clone(),
            x: 0,
            y: 38,
            cols: 64,
            rows: 38,
        });
        panes.push(shell);
        assert_eq!(
            judge_daemon_shape(&panes, Some(&geometry)),
            DaemonShape::Misshapen {
                faults: vec![
                    DaemonShapeFault::ContentNotFullHeight,
                    DaemonShapeFault::RuntimeSplit
                ],
            },
            "aligned sidebar neighbours would fill the loop instead"
        );
    }

    #[test]
    fn shape_close_uses_only_the_post_wake_decision_and_propagates_failures() {
        use std::cell::RefCell;
        let panel = PaneId::from_parts(MuxName::Tmux, "%3");
        let other = PaneId::from_parts(MuxName::Tmux, "%4");
        for (fresh, wake_ok, close_ok, expected) in [
            (Some(panel.clone()), true, true, ShapeCloseOutcome::Closed),
            (Some(other), true, true, ShapeCloseOutcome::Left),
            (None, true, true, ShapeCloseOutcome::Left),
            (Some(panel.clone()), false, true, ShapeCloseOutcome::Retry),
            (Some(panel.clone()), true, false, ShapeCloseOutcome::Retry),
        ] {
            let events = RefCell::new(Vec::new());
            assert_eq!(
                close_shape_loop_with(
                    &panel,
                    || {
                        events.borrow_mut().push("wake");
                        wake_ok
                    },
                    || {
                        events.borrow_mut().push("read");
                        Ok(fresh.clone())
                    },
                    || {
                        events.borrow_mut().push("close");
                        close_ok
                    },
                ),
                expected
            );
            let expected_events = if !wake_ok {
                vec!["wake"]
            } else if fresh.as_ref() == Some(&panel) {
                vec!["wake", "read", "close"]
            } else {
                vec!["wake", "read"]
            };
            assert_eq!(*events.borrow(), expected_events);
        }
        assert_eq!(
            close_shape_loop_with(
                &panel,
                || true,
                || Err(crate::mux::MuxErr::Output {
                    program: "fake".into(),
                    reason: "read failed".into()
                }),
                || panic!("a failed fresh read must not close")
            ),
            ShapeCloseOutcome::Retry
        );
    }
}

#[test]
fn daemon_frame_classifier_repairs_bad_truth_and_preserves_closed_view() {
    let now_ms = crate::utils::time::unix_now_ms();
    for mux in [MuxName::Tmux, MuxName::Zellij] {
        let healthy = healthy_daemon_frame(now_ms, mux);
        assert_eq!(
            classify_daemon_frame(Some(&healthy), "rimz-demo", &daemon_view(), now_ms),
            DaemonFrameAction::Skip,
        );

        let mut missing = healthy.clone();
        // Removing one pane directly is the backend-neutral missing case.
        missing.tabs[0].panes.pop();
        assert_eq!(
            classify_daemon_frame(Some(&missing), "rimz-demo", &daemon_view(), now_ms),
            DaemonFrameAction::Repair,
        );
        assert_eq!(
            classify_daemon_frame(Some(&healthy), "other", &daemon_view(), now_ms),
            DaemonFrameAction::Repair,
        );
        assert_eq!(
            classify_daemon_frame(
                Some(&healthy),
                "rimz-demo",
                &daemon_view(),
                now_ms + crate::sidebar::timing::EVENT_PANE_TTL.as_millis() as u64 + 1,
            ),
            DaemonFrameAction::Repair,
        );

        let closed = crate::sidebar::frame::assemble_frame(
            vec![pane(Some("zsh"), Some("work"))],
            now_ms,
            "rimz-demo".to_owned(),
        );
        assert_eq!(
            classify_daemon_frame(Some(&closed), "rimz-demo", &daemon_view(), now_ms),
            DaemonFrameAction::Skip,
        );
    }
}
