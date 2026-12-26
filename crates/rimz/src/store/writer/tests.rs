use std::cell::Cell;

use serde_json::json;

use super::*;
use crate::agents::AgentState;
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::ids::{AgentKind, AgentSessionId, WorkspaceId};
use crate::store::event::MessageEventMethod;
use crate::store::message::{DeliveryGate, MessageRecord, MessageStatus};
use crate::workspace::WorkspaceResolver;

pub(super) fn account_test_home(test: &str) -> bool {
    if std::env::var_os("RIMZ_TEST_ACCOUNT_HOME").is_some() {
        return false;
    }
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".rimz")).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("HOME", home.path())
        .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path().join(".rimz"))
        .env("RIMZ_TEST_ACCOUNT_HOME", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
struct CarryoverJson {
    #[serde(default)]
    agents: Vec<AgentState>,
    #[serde(default)]
    resume_outcomes: Vec<serde_json::Value>,
}

fn read_test_carryover(path: &Path) -> CarryoverJson {
    serde_json::from_slice(&std::fs::read(path).expect("read carryover")).expect("parse carryover")
}

fn write_test_carryover(path: &Path, agents: Vec<AgentState>) {
    crate::disk::atomic::write_temp_then_rename(
        path,
        &CarryoverJson {
            agents,
            ..Default::default()
        },
    )
    .expect("write carryover");
}

#[test]
fn record_launch_warnings_appends_one_frame() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace_id, dir.path()).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    store
        .record_launch_warnings(
            &AgentKind::new_unchecked("codex"),
            &AgentSessionId::from("sess-1"),
            Some(&AgentSessionId::from("launch-1")),
            "session",
            vec!["degraded launch".into()],
        )
        .unwrap();
    let events = store.read_events().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].method, "agent.launch_warnings");
    assert_eq!(
        events[0].params_value(),
        json!({"agent_id": "sess-1", "launch_id": "launch-1", "warnings": ["degraded launch"]})
    );
}

#[test]
fn launch_batch_pins_named_and_default_accounts_over_the_room_selection() {
    let kind = AgentKind::new_unchecked("claude");
    let room = crate::ids::RoomLogins::from([(kind.clone(), "personal".parse().unwrap())]);
    for name in ["work", "default"] {
        let mut request = launch_request("launch-test", AgentLaunchName::Mint);
        request.kind = kind.clone();
        request.login = LaunchLogin::Pinned(name.parse().unwrap());
        request.launch.login = Some("ignored".parse().unwrap());
        let identities =
            allocate_agent_launch_identities(&[request], &Vec::new().into(), &room.clone().into())
                .unwrap();
        assert_eq!(
            identities[0]
                .launch
                .login
                .as_ref()
                .map(crate::ids::LoginName::as_str),
            (name != "default").then_some(name)
        );
    }
}

#[test]
fn launch_event_builder_preserves_serialized_state_shapes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).expect("runtime paths");
    let store = Store::open(paths, runtime).expect("open store");
    let run_id = crate::ids::RunId::new();
    let pane_id = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%7");
    let request = AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: AgentKind::new_unchecked("codex"),
        agent_id: AgentSessionId::from("launch_follow_up"),
        name: AgentLaunchName::Explicit("writer".to_owned()),
        launch: LaunchParams {
            loop_fire: None,
            epoch: None,
            automation: None,
            checkout: None,
            add_dirs: Vec::new(),
            untrusted_checkout: false,
            record: None,
            parent_agent_id: Some(AgentSessionId::from("parent-session")),
            parent_agent_kind: Some(AgentKind::new_unchecked("claude")),
            launch_depth: Some(2),
            launched_by: None,
            report_to: crate::agents::ReportTo::Launcher,
            profile: Some("codex-coder".to_owned()),
            profile_scope: None,
            login: None,
            tier: None,
            middleware: None,
            labels: ["heavy", "acct:work"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            mode: Some(crate::agents::PermissionMode::Yolo),
            isolation: Some(crate::config::Isolation::Scoped),
            role: Some("coder".to_owned()),
            model: Some("gpt-5.6-sol".to_owned()),
            effort: Some("xhigh".to_owned()),
            fast: None,
            code_mode: None,
            budget: Some("$2.00/day".to_owned()),
            team: Some("forge".to_owned()),
            loop_task: None,
            loop_booked_by: vec![crate::agents::LaunchedBy {
                kind: AgentKind::new_unchecked("claude"),
                agent_id: AgentSessionId::from("booker"),
            }],
            loop_on: Some(crate::config::CheckOn::Fail),
            launch_group: Some("launch_group_1".to_owned()),
            launch_ordinal: Some(1),
            channel: None,
            lane: Some(
                crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo")
                    .named("identity-channel".parse().unwrap()),
            ),
            kind_ordinal: Some(2),
            molted_from: None,
        },
        run_id: Some(run_id.clone()),
        prompt: Some("  build it  ".to_owned()),
    };
    let mut request = request;
    let mut launch = serde_json::to_value(&request.launch).unwrap();
    launch["add_dirs"] = serde_json::json!(["/added checkout"]);
    launch["untrusted_checkout"] = true.into();
    request.launch = serde_json::from_value(launch).unwrap();
    let batch = store
        .begin_agent_launch_batch(
            &[request],
            AgentLaunchScope {
                session_name: "rimz-test".to_owned(),
                cwd: PathBuf::from("/repo-worktrees/auth"),
                branch: Some("feat/auth".to_owned()),
                description: Some("  launch description  ".to_owned()),
            },
        )
        .expect("begin launch batch");
    let identity = batch.single_identity().expect("one identity");
    let digest = "a".repeat(64);
    store
        .bind_agent_launch(
            identity,
            "rimz-test",
            Path::new("/wrapper/cwd"),
            &pane_id,
            Some(&digest),
        )
        .expect("bind launch");
    store
        .fail_agent_launch(identity, "rimz-test", Path::new("/restart/cwd"))
        .expect("sparse fail launch");
    store
        .fail_agent_launch_batch(&batch)
        .expect("fail same-process batch");

    let events = store.read_events().expect("read launches");
    let payloads = events
        .iter()
        .map(|event| {
            let crate::store::event::EventKind::AgentLaunch(payload) = event.kind() else {
                panic!("agent launch event")
            };
            payload
        })
        .collect::<Vec<_>>();
    assert_eq!(payloads.len(), 4);
    for payload in &payloads {
        let launch = serde_json::to_value(&payload.launch).unwrap();
        assert_eq!(launch["add_dirs"], serde_json::json!(["/added checkout"]));
        assert_eq!(launch["untrusted_checkout"], true);
        assert_eq!(launch["labels"], serde_json::json!(["acct:work", "heavy"]));
        assert_eq!(
            launch["loop_booked_by"],
            serde_json::json!([{"kind": "claude", "agent_id": "booker"}])
        );
        assert_eq!(launch["loop_on"], "fail");
    }
    assert_eq!(
        payloads
            .iter()
            .map(|payload| payload.system_prompt_digest.as_deref())
            .collect::<Vec<_>>(),
        [None, Some(digest.as_str()), None, None],
    );
    for event in &events {
        assert_eq!(event.workspace_id, workspace_id);
        assert_eq!(event.session_name, "rimz-test");
        assert_eq!(event.source, "codex");
        assert_eq!(event.source_kind, "agent");
        assert_eq!(event.method, "agent.launched");
    }
    for payload in &payloads {
        assert_eq!(payload.agent_id, identity.agent_id);
        assert_eq!(payload.launch_id.as_ref(), Some(&identity.agent_id));
        assert_eq!(payload.agent_name, "writer");
        assert!(payload.agent_name_explicit);
        assert_eq!(payload.launch, identity.launch);
        assert_eq!(payload.run_id, Some(run_id.clone()));
        assert_eq!(payload.prompt.as_deref(), Some("  build it  "));
        assert_eq!(
            payload.launch.parent_agent_id.as_deref(),
            Some("parent-session")
        );
        assert_eq!(
            payload.launch.parent_agent_kind.as_ref(),
            Some(&AgentKind::new_unchecked("claude"))
        );
        assert_eq!(payload.launch.launch_depth, Some(2));
    }

    let starting = &payloads[0];
    assert_eq!(
        starting
            .launch
            .lane
            .as_ref()
            .and_then(crate::ids::Lane::pin_name)
            .as_ref()
            .map(crate::ids::LaneName::as_str),
        Some("identity-channel")
    );
    assert_eq!(starting.state, AgentLaunchState::Starting);
    assert_eq!(starting.pane_id, None);
    assert_eq!(starting.runtime_owner, None);
    assert_eq!(
        starting.worktree_path.as_deref(),
        Some("/repo-worktrees/auth")
    );
    assert_eq!(starting.worktree_branch.as_deref(), Some("feat/auth"));
    assert_eq!(starting.description.as_deref(), Some("launch description"));

    let bound = &payloads[1];
    assert_eq!(bound.state, AgentLaunchState::Bound);
    assert_eq!(bound.pane_id.as_ref(), Some(&pane_id));
    assert_eq!(bound.worktree_path.as_deref(), Some("/wrapper/cwd"));
    assert_eq!(bound.worktree_branch, None);
    assert_eq!(bound.description, None);
    assert_eq!(
        bound
            .launch
            .lane
            .as_ref()
            .and_then(crate::ids::Lane::pin_name)
            .as_ref()
            .map(crate::ids::LaneName::as_str),
        Some("identity-channel")
    );
    assert_eq!(
        bound.runtime_owner,
        Some(runtime::current_process_owner(
            RuntimeOwnerKind::Agent,
            "launch_follow_up"
        ))
    );

    let sparse_failed = &payloads[2];
    assert_eq!(sparse_failed.state, AgentLaunchState::Failed);
    assert_eq!(sparse_failed.worktree_path.as_deref(), Some("/restart/cwd"));
    assert_eq!(sparse_failed.worktree_branch, None);
    assert_eq!(sparse_failed.description, None);
    assert_eq!(sparse_failed.pane_id, None);
    assert_eq!(sparse_failed.runtime_owner, None);

    let same_process_failed = &payloads[3];
    assert_eq!(same_process_failed.state, AgentLaunchState::Failed);
    assert_eq!(
        same_process_failed.worktree_path.as_deref(),
        Some("/repo-worktrees/auth")
    );
    assert_eq!(
        same_process_failed.worktree_branch.as_deref(),
        Some("feat/auth")
    );
    assert_eq!(same_process_failed.description, None);
    assert_eq!(
        same_process_failed
            .launch
            .lane
            .as_ref()
            .and_then(crate::ids::Lane::pin_name)
            .as_ref()
            .map(crate::ids::LaneName::as_str),
        Some("identity-channel")
    );
}

#[test]
fn attach_agent_pane_records_process_owned_placement() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime_paths =
        RuntimePaths::under(workspace_id.clone(), dir.path()).expect("runtime paths");
    let store = Store::open(paths, runtime_paths).expect("open store");
    let kind = AgentKind::new_unchecked("codex");
    let agent_id = AgentSessionId::from("sess-resumed");
    let launch_id = AgentSessionId::from("launch-resumed");
    let pane_id = crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%4");
    let owner = crate::pane::RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "sess-resumed",
        43,
        Some("provider-start".to_owned()),
    );

    store
        .attach_agent_pane(
            &kind,
            &agent_id,
            Some(&launch_id),
            &"personal".parse().expect("login name"),
            "rimz-test",
            &pane_id,
            owner.clone(),
            Some(crate::config::Isolation::Scoped),
            Some(crate::config::Isolation::Scoped),
            Some(&LaunchParams {
                epoch: Some(2),
                labels: ["heavy", "acct:work"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                ..LaunchParams::default()
            }),
        )
        .expect("attach resumed agent");

    let events = store
        .read_events()
        .expect("read attach")
        .into_iter()
        .filter(|event| event.method == "agent.attached")
        .collect::<Vec<_>>();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.workspace_id, workspace_id);
    assert_eq!(event.session_name, "rimz-test");
    assert_eq!(event.source, "codex");
    assert_eq!(event.source_kind, "agent");
    assert_eq!(event.method, "agent.attached");
    let crate::store::event::EventKind::AgentAttach(payload) = event.kind() else {
        panic!("agent attach event")
    };
    assert_eq!(payload.agent_id, agent_id);
    assert_eq!(payload.launch_id, Some(launch_id.clone()));
    assert_eq!(
        payload.epoch,
        Some(2),
        "the attach carries its wrapper's epoch"
    );
    assert_eq!(payload.pane_id, pane_id);
    assert_eq!(payload.pane_pid, Some(std::process::id()));
    assert_eq!(payload.runtime_owner, owner);
    assert_eq!(payload.isolation, Some(crate::config::Isolation::Scoped));
    assert_eq!(payload.login, Some("personal".parse().expect("login name")));
    assert_eq!(
        payload.labels,
        ["acct:work", "heavy"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );

    let row_key = || {
        let projection = store
            .runtime_projection(crate::RuntimeScope::Audit)
            .expect("projection");
        crate::store::snapshot::find_agent(&projection.agents, &kind, &agent_id)
            .expect("attached row")
            .login_key()
            .to_string()
    };
    assert_eq!(row_key(), "codex@personal");
    let same_epoch = LaunchParams {
        epoch: Some(2),
        ..LaunchParams::default()
    };
    store
        .attach_agent_pane(
            &kind,
            &agent_id,
            Some(&launch_id),
            &crate::ids::LoginName::default(),
            "rimz-test",
            &pane_id,
            owner.clone(),
            None,
            None,
            Some(&same_epoch),
        )
        .expect("attach under the default account");
    assert_eq!(row_key(), "codex@default");

    use crate::agents::PermissionMode::Auto;
    for (launch, expected) in [
        (
            Some(LaunchParams {
                mode: Some(Auto),
                ..same_epoch.clone()
            }),
            Some(Auto),
        ),
        (None, Some(Auto)),
        (Some(same_epoch), Some(Auto)),
    ] {
        store
            .attach_agent_pane(
                &kind,
                &agent_id,
                Some(&launch_id),
                &crate::ids::LoginName::default(),
                "rimz-test",
                &pane_id,
                owner.clone(),
                None,
                None,
                launch.as_ref(),
            )
            .unwrap();
        let projection = store
            .runtime_projection(crate::RuntimeScope::Audit)
            .unwrap();
        let row = crate::store::snapshot::find_agent(&projection.agents, &kind, &agent_id).unwrap();
        assert_eq!(row.mode, expected, "record-less resume and fresh attach");
        assert!(
            row.record.is_none(),
            "a record-less attach stays record-less"
        );
    }
}

#[test]
fn attaching_a_pane_takes_its_session_out_of_pending_recovery() {
    use crate::store::pending_recovery;

    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime_paths = RuntimePaths::under(workspace_id, dir.path()).expect("runtime paths");
    let store = Store::open(paths.clone(), runtime_paths).expect("open store");
    let kind = AgentKind::new_unchecked("claude");
    let resumed = AgentSessionId::from("resumed");
    let parked = AgentSessionId::from("parked");
    pending_recovery::park(
        &paths,
        &[
            (kind.clone(), resumed.clone()),
            (kind.clone(), parked.clone()),
        ]
        .into(),
    )
    .expect("park");
    let attach = |agent_id: &AgentSessionId| {
        store
            .attach_agent_pane(
                &kind,
                agent_id,
                None,
                &crate::ids::LoginName::default(),
                "rimz-test",
                &crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%4"),
                crate::pane::RuntimeOwner::new(
                    RuntimeOwnerKind::Agent,
                    agent_id.as_str(),
                    43,
                    None,
                ),
                None,
                None,
                None,
            )
            .expect("attach");
    };

    attach(&resumed);
    assert_eq!(
        pending_recovery::read(&paths.pending_recovery),
        [(kind.clone(), parked.clone())].into()
    );

    let record = std::fs::read(&paths.pending_recovery).expect("record");
    attach(&AgentSessionId::from("unparked"));
    assert_eq!(
        std::fs::read(&paths.pending_recovery).expect("record"),
        record
    );
}

#[test]
fn attaching_a_seeded_pane_keeps_its_session_pending() {
    use crate::store::pending_recovery;

    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace, dir.path()).expect("runtime paths");
    let store = Store::open(paths.clone(), runtime).expect("store");
    std::fs::create_dir_all(paths.pending_recovery.parent().expect("record parent"))
        .expect("record directory");
    std::fs::write(
        &paths.pending_recovery,
        r#"{"version":1,"agents":[["claude","resumed"]],"seeded":[["claude","resumed"]]}"#,
    )
    .expect("seeded record");
    let before = std::fs::read(&paths.pending_recovery).expect("record");
    let kind = AgentKind::new_unchecked("claude");
    let agent_id = AgentSessionId::from("resumed");

    store
        .attach_agent_pane(
            &kind,
            &agent_id,
            None,
            &crate::ids::LoginName::default(),
            "rimz-test",
            &crate::ids::PaneId::from_parts(crate::ids::MuxName::Tmux, "%4"),
            crate::pane::RuntimeOwner::new(RuntimeOwnerKind::Agent, agent_id.as_str(), 43, None),
            None,
            None,
            None,
        )
        .expect("attach");

    assert_eq!(
        pending_recovery::read(&paths.pending_recovery),
        [(kind, agent_id)].into()
    );
    assert_eq!(
        std::fs::read(&paths.pending_recovery).expect("record"),
        before
    );
}

#[test]
fn launch_event_builder_omits_blank_text() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id, dir.path()).expect("runtime paths");
    let store = Store::open(paths, runtime).expect("open store");
    let request = AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: AgentKind::new_unchecked("codex"),
        agent_id: AgentSessionId::from("launch_fallback"),
        name: AgentLaunchName::Mint,
        launch: LaunchParams::default(),
        run_id: None,
        prompt: Some("  ".to_owned()),
    };
    store
        .begin_agent_launch_batch(
            &[request],
            AgentLaunchScope {
                session_name: "rimz-test".to_owned(),
                cwd: PathBuf::from("/repo"),
                branch: None,
                description: Some("  ".to_owned()),
            },
        )
        .expect("begin launch batch");
    let events = store.read_events().expect("read launch");
    let crate::store::event::EventKind::AgentLaunch(payload) = events[0].kind() else {
        panic!("agent launch event")
    };
    assert_eq!(payload.prompt, None);
    assert_eq!(payload.description, None);
}

#[test]
fn allocating_a_handle_clears_its_leftover_tmp_and_out() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id, dir.path()).expect("runtime paths");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    let leftovers = [
        paths.temp_unit_dir(Some("reused")).join("note"),
        paths.out_reader_dir(Some("reused")).join("child.output"),
    ];
    let neighbour = paths.temp_unit_dir(Some("neighbour")).join("note");
    for path in leftovers.iter().chain([&neighbour]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"earlier owner").unwrap();
    }
    store
        .begin_agent_launch_batch(
            &[AgentLaunchRequest {
                login: crate::store::writer::LaunchLogin::RoomDefault,
                kind: AgentKind::new_unchecked("codex"),
                agent_id: AgentSessionId::from("launch_reused"),
                name: AgentLaunchName::Explicit("reused".to_owned()),
                launch: LaunchParams::default(),
                run_id: None,
                prompt: None,
            }],
            AgentLaunchScope {
                session_name: "rimz-test".to_owned(),
                cwd: dir.path().to_path_buf(),
                branch: None,
                description: None,
            },
        )
        .expect("begin launch batch");
    for path in &leftovers {
        assert!(!path.parent().unwrap().exists(), "{}", path.display());
    }
    assert!(neighbour.exists());
}

#[test]
fn an_unremovable_leftover_unit_does_not_fail_the_launch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id, dir.path()).expect("runtime paths");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    let stuck = paths.temp_unit_dir(Some("reused"));
    std::fs::create_dir_all(stuck.parent().unwrap()).unwrap();
    std::fs::write(&stuck, b"earlier owner").unwrap();
    let batch = store.begin_agent_launch_batch(
        &[AgentLaunchRequest {
            login: crate::store::writer::LaunchLogin::RoomDefault,
            kind: AgentKind::new_unchecked("codex"),
            agent_id: AgentSessionId::from("launch_reused"),
            name: AgentLaunchName::Explicit("reused".to_owned()),
            launch: LaunchParams::default(),
            run_id: None,
            prompt: None,
        }],
        AgentLaunchScope {
            session_name: "rimz-test".to_owned(),
            cwd: dir.path().to_path_buf(),
            branch: None,
            description: None,
        },
    );
    assert_eq!(
        batch.expect("launch survives").identities()[0].name,
        "reused"
    );
    assert!(stuck.is_file(), "leftover file must have survived ENOTDIR");
}

#[test]
fn launch_batch_keeps_request_and_follow_up_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id, dir.path()).expect("runtime paths");
    let store = Store::open(paths, runtime).expect("open store");
    let requests = ["first", "second"].map(|name| AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: AgentKind::new_unchecked("codex"),
        agent_id: AgentSessionId::from(format!("launch-{name}")),
        name: AgentLaunchName::Explicit(name.to_owned()),
        launch: LaunchParams::default(),
        run_id: None,
        prompt: None,
    });
    let batch = store
        .begin_agent_launch_batch(
            &requests,
            AgentLaunchScope {
                session_name: "rimz-test".to_owned(),
                cwd: dir.path().to_path_buf(),
                branch: None,
                description: None,
            },
        )
        .expect("begin launch batch");
    assert_eq!(
        batch
            .identities()
            .iter()
            .map(|identity| identity.name.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );

    store
        .fail_agent_launch_batch(&batch)
        .expect("fail launch batch");
    let events = store.read_events().expect("read launch events");
    assert_eq!(events[0].timestamp, events[1].timestamp);
    let states = events
        .iter()
        .filter_map(|event| {
            let crate::store::event::EventKind::AgentLaunch(payload) = event.kind() else {
                return None;
            };
            Some((payload.agent_name, payload.state))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        states,
        [
            ("first".to_owned(), AgentLaunchState::Starting),
            ("second".to_owned(), AgentLaunchState::Starting),
            ("first".to_owned(), AgentLaunchState::Failed),
            ("second".to_owned(), AgentLaunchState::Failed),
        ]
    );
}

#[test]
fn launch_batch_failure_keeps_earlier_identity_committed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id, dir.path()).expect("runtime paths");
    let store = Store::open(paths, runtime).expect("open store");
    let requests = ["first", "second"].map(|name| AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: AgentKind::new_unchecked("codex"),
        agent_id: AgentSessionId::from(format!("launch-{name}")),
        name: AgentLaunchName::Explicit(name.to_owned()),
        launch: LaunchParams::default(),
        run_id: None,
        prompt: None,
    });
    let batch = store
        .begin_agent_launch_batch(
            &requests,
            AgentLaunchScope {
                session_name: "rimz-test".to_owned(),
                cwd: dir.path().to_path_buf(),
                branch: None,
                description: None,
            },
        )
        .expect("begin launch batch");
    let mut attempted = 0;

    let result = store.fail_agent_launch_batch_with(&batch, |store, identity, scope| {
        attempted += 1;
        if attempted == 2 {
            return Err(StoreErr::AgentLaunchIdentity(
                "injected second append failure".to_owned(),
            ));
        }
        store.fail_agent_launch_in_scope(identity, scope)
    });

    assert!(result.is_err());
    let failures = store
        .read_events()
        .expect("read launch events")
        .into_iter()
        .filter_map(|event| {
            let crate::store::event::EventKind::AgentLaunch(payload) = event.kind() else {
                return None;
            };
            (payload.state == AgentLaunchState::Failed).then_some(payload.agent_name)
        })
        .collect::<Vec<_>>();
    assert_eq!(failures, ["first"]);
}

#[test]
fn launch_state_appends_preserve_allocated_identity_and_fold_state() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).expect("runtime paths");
    let store = Store::open(paths, runtime).expect("open store");
    let request = AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("launch_state_flow"),
        name: AgentLaunchName::Explicit("planner".to_owned()),
        launch: LaunchParams {
            profile: Some("claude-planner".to_owned()),
            role: Some("planner".to_owned()),
            team: Some("forge".to_owned()),
            launch_group: Some("launch_group_1".to_owned()),
            launch_ordinal: Some(3),
            lane: Some(
                crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo")
                    .named("auth".parse().unwrap()),
            ),
            model: Some("sonnet".to_owned()),
            effort: Some("high".to_owned()),
            ..LaunchParams::default()
        },
        run_id: None,
        prompt: None,
    };
    let batch = store
        .begin_agent_launch_batch(
            &[request],
            AgentLaunchScope {
                session_name: "rimz-test".to_owned(),
                cwd: dir.path().to_path_buf(),
                branch: Some("auth".to_owned()),
                description: None,
            },
        )
        .expect("allocate launch");
    let pane_id = crate::ids::PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_4");
    store
        .bind_agent_launch(
            batch.single_identity().expect("one identity"),
            "rimz-test",
            dir.path(),
            &pane_id,
            None,
        )
        .expect("bind launch");
    store.fail_agent_launch_batch(&batch).expect("fail launch");

    let projection = store
        .runtime_projection(crate::store::runtime::RuntimeScope::Audit)
        .expect("project launches");
    let [agent] = projection.agents.as_slice() else {
        panic!("one launch")
    };
    assert_eq!(agent.agent_id, batch.identities()[0].agent_id);
    assert_eq!(agent.name.as_deref(), Some("planner"));
    assert!(agent.name_explicit);
    assert_eq!(agent.profile.as_deref(), Some("claude-planner"));
    assert_eq!(agent.role.as_deref(), Some("planner"));
    assert_eq!(agent.team.as_deref(), Some("forge"));
    assert_eq!(agent.launch_group.as_deref(), Some("launch_group_1"));
    assert_eq!(agent.launch_ordinal, Some(3));
    assert_eq!(agent.channel.as_deref(), Some("auth"));
    assert_eq!(agent.model.as_deref(), Some("sonnet"));
    assert_eq!(agent.effort.as_deref(), Some("high"));
    assert_eq!(agent.status, crate::agents::AgentStatus::Failed);
    assert_eq!(
        agent.pane.as_ref().map(|pane| &pane.pane_id),
        Some(&pane_id)
    );
}

#[test]
fn cancelling_a_never_bound_launch_is_idempotent_and_refuses_a_bound_row() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let store = Store::open(
        StatePaths::under(id.clone(), dir.path()).unwrap(),
        RuntimePaths::under(id, dir.path()).unwrap(),
    )
    .unwrap();
    let scope = AgentLaunchScope {
        session_name: "session".into(),
        cwd: dir.path().into(),
        branch: None,
        description: None,
    };
    let batch = store
        .begin_agent_launch_batch(
            &[launch_request("launch_never_bound", AgentLaunchName::Mint)],
            scope.clone(),
        )
        .unwrap();
    let identity = batch.single_identity().unwrap();
    let cancel = || {
        store
            .cancel_unbound_agent_launch(&identity.kind, &identity.agent_id, "session", dir.path())
            .unwrap()
    };
    assert!(cancel());
    let after = store.read_events().unwrap();
    assert!(cancel());
    assert_eq!(store.read_events().unwrap(), after);
    let row = store.snapshot().unwrap().agents[0].clone();
    assert_eq!(row.status, crate::agents::AgentStatus::Failed);
    assert!(
        row.ended_at.is_none(),
        "a cancelled reservation is not a session end"
    );

    let pane = crate::ids::PaneId::parse("tmux:%1").unwrap();
    store
        .bind_agent_launch(identity, "session", dir.path(), &pane, None)
        .unwrap();
    let before = store.read_events().unwrap();
    assert!(!cancel(), "binding records the wrapper's owner");
    assert_eq!(store.read_events().unwrap(), before);

    let observation = crate::agents::AgentLifecycleObservation::new(
        Some("provider-session".into()),
        crate::agents::LifecycleSignal::Registered,
    );
    let mut observation = observation;
    observation.agent_name = Some(identity.name.clone());
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            store.paths().workspace_id.clone(),
            "session",
            identity.kind.as_str(),
            "SessionStart",
            &observation,
        ))
        .unwrap();
    let before = store.read_events().unwrap();
    assert!(
        !cancel(),
        "a provider session must never be cancelled as a reservation"
    );
    assert!(
        store
            .snapshot()
            .unwrap()
            .agents
            .iter()
            .any(|row| row.agent_id == "provider-session")
    );
    assert!(
        !store
            .cancel_unbound_agent_launch(
                &identity.kind,
                &"provider-session".into(),
                "session",
                dir.path(),
            )
            .unwrap()
    );
    assert_eq!(store.read_events().unwrap(), before);
}

#[test]
fn record_room_bin_publishes_a_sweep_safe_spawn_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let workspace = WorkspaceResolver::resolve(&project, None).expect("workspace");
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state");
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    let first_dir = dir.path().join("builds/first");
    let first = first_dir.join("rimz");
    crate::disk::atomic::write_executable_bytes_atomically(&first, b"first build")
        .expect("write first build");

    store
        .record_room_bin(&workspace, first.clone(), "build-1".to_owned())
        .expect("record owner bin");
    assert_eq!(std::fs::read(&paths.room_bin).unwrap(), b"first build");
    std::fs::remove_dir_all(first_dir).expect("sweep first build");
    assert_eq!(std::fs::read(&paths.room_bin).unwrap(), b"first build");

    store
        .record_workspace(&workspace)
        .expect("generic rerecord preserves owner bin");

    let preserved = record::read(&paths.workspace_record).expect("read record");
    assert_eq!(preserved.rimz_bin.as_deref(), Some(first.as_path()));
    assert_eq!(preserved.rimz_build.as_deref(), Some("build-1"));

    let second = dir.path().join("builds/second/rimz");
    crate::disk::atomic::write_executable_bytes_atomically(&second, b"second build")
        .expect("write second build");
    store
        .record_room_bin(&workspace, second.clone(), "build-2".to_owned())
        .expect("replace owner bin");

    assert_eq!(std::fs::read(&paths.room_bin).unwrap(), b"second build");
    let replaced = record::read(&paths.workspace_record).expect("read replacement");
    assert_eq!(replaced.rimz_bin.as_deref(), Some(second.as_path()));
    assert_eq!(replaced.rimz_build.as_deref(), Some("build-2"));
}

#[test]
fn room_account_switch_preserves_other_defaults_and_returns_the_prior_login() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    let claude = AgentKind::new_unchecked("claude");
    let codex = AgentKind::new_unchecked("codex");
    let work = "work".parse().unwrap();
    let personal = "personal".parse().unwrap();
    store.record_workspace(&workspace).unwrap();
    assert_eq!(
        store.switch_room_login(&workspace, &claude, &work).unwrap(),
        Default::default()
    );
    assert_eq!(
        record::read(&paths.workspace_record).unwrap().pins,
        crate::ids::RoomLogins::from([(claude.clone(), work.clone())])
    );
    store
        .switch_room_login(&workspace, &codex, &personal)
        .unwrap();
    assert_eq!(
        store
            .switch_room_login(&workspace, &claude, &personal)
            .unwrap(),
        Some(work)
    );
    let logins = record::read(&paths.workspace_record).unwrap().pins;
    assert_eq!(logins.get(&claude), Some(&personal));
    assert_eq!(logins.get(&codex), Some(&personal));
    assert_eq!(
        store
            .switch_room_login(&workspace, &claude, &personal)
            .unwrap(),
        Some(personal)
    );
    assert!(store.read_events().unwrap().is_empty());
}

#[test]
fn unpin_room_logins_removes_only_named_kinds_and_skips_absent_rewrites() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    let claude = AgentKind::new_unchecked("claude");
    let codex = AgentKind::new_unchecked("codex");
    let pi = AgentKind::new_unchecked("pi");
    let grok = AgentKind::new_unchecked("grok");
    let opencode = AgentKind::new_unchecked("opencode");
    let work: crate::ids::LoginName = "work".parse().unwrap();
    let personal: crate::ids::LoginName = "personal".parse().unwrap();
    let team: crate::ids::LoginName = "team".parse().unwrap();
    let default = crate::ids::LoginName::default_login();

    assert!(
        store
            .unpin_room_logins(&workspace, [&claude])
            .unwrap()
            .is_empty()
    );
    assert!(
        !paths.workspace_record.exists(),
        "absent record is not created"
    );

    store.switch_room_login(&workspace, &claude, &work).unwrap();
    store
        .switch_room_login(&workspace, &codex, &personal)
        .unwrap();
    store.switch_room_login(&workspace, &pi, &team).unwrap();
    store
        .switch_room_login(&workspace, &opencode, &default)
        .unwrap();

    assert_eq!(
        store
            .unpin_room_logins(&workspace, [&claude, &codex, &grok, &opencode])
            .unwrap(),
        crate::ids::RoomLogins::from([
            (claude.clone(), work.clone()),
            (codex.clone(), personal),
            (opencode, default),
        ])
    );
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&paths.workspace_record).unwrap()).unwrap();
    assert_eq!(
        written["pins"],
        json!({"pi": "team"}),
        "concurrently pinned unnamed kind survives"
    );

    let before = std::fs::read(&paths.workspace_record).unwrap();
    assert!(
        store
            .unpin_room_logins(&workspace, [&claude, &grok])
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        std::fs::read(&paths.workspace_record).unwrap(),
        before,
        "unpinning only absent kinds does not rewrite the record"
    );

    assert_eq!(
        store.unpin_room_logins(&workspace, [&pi]).unwrap(),
        crate::ids::RoomLogins::from([(pi, team)])
    );
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&paths.workspace_record).unwrap()).unwrap();
    assert!(
        written.get("pins").is_none(),
        "removing the last pin omits pins: {written}"
    );
}

#[test]
fn birth_pins_refuse_a_differing_pin_without_partial_writes() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    let claude = AgentKind::new_unchecked("claude");
    store
        .switch_room_login(&workspace, &claude, &"work".parse().unwrap())
        .unwrap();
    let before = std::fs::read(&paths.workspace_record).unwrap();
    let requested = crate::ids::RoomLogins::from([
        (claude, "personal".parse().unwrap()),
        (AgentKind::new_unchecked("codex"), "work".parse().unwrap()),
    ]);
    let error = store.pin_room_logins(&workspace, &requested).unwrap_err();
    assert_eq!(
        error.to_string(),
        "this room uses claude account `work`, not `personal`; switch it with `rimz accounts use claude personal`"
    );
    assert_eq!(std::fs::read(&paths.workspace_record).unwrap(), before);
    store
        .pin_room_logins(&workspace, &crate::ids::RoomLogins::new())
        .unwrap();
    assert_eq!(std::fs::read(&paths.workspace_record).unwrap(), before);

    let mut seeded = record::read(&paths.workspace_record).unwrap();
    seeded.updated_at = jiff::Timestamp::UNIX_EPOCH;
    record::write(&paths, &seeded).unwrap();
    let before_equal = std::fs::read(&paths.workspace_record).unwrap();
    let same = crate::ids::RoomLogins::from([(
        AgentKind::new_unchecked("claude"),
        "work".parse().unwrap(),
    )]);
    store.pin_room_logins(&workspace, &same).unwrap();
    assert_eq!(
        std::fs::read(&paths.workspace_record).unwrap(),
        before_equal,
        "pinning already-equal room logins must leave workspace.json bytes untouched"
    );
}

#[test]
fn workspace_record_setters_update_only_their_own_fields() {
    let claude = AgentKind::new_unchecked("claude");
    let codex = AgentKind::new_unchecked("codex");
    let pi = AgentKind::new_unchecked("pi");
    let work: crate::ids::LoginName = "work".parse().unwrap();
    let personal: crate::ids::LoginName = "personal".parse().unwrap();
    let team: crate::ids::LoginName = "team".parse().unwrap();
    let ops: crate::ids::LoginName = "ops".parse().unwrap();
    let bash = record::AgentShell {
        name: "bash".into(),
        path: "/bin/bash".into(),
    };
    let new_skipped = vec![record::SkippedSetting {
        setting: "agents.mode".to_owned(),
        message: "replaced skip".to_owned(),
    }];

    for case in [
        "set_terminal_path",
        "set_skipped_settings",
        "switch_room_login",
        "unpin_room_logins",
        "pin_room_logins",
        "set_room_birth_settings",
        "rewrite_workspace_identity",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let workspace = WorkspaceResolver::resolve(&project, None).unwrap();
        let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
        let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
        let store = Store::open(paths.clone(), runtime).unwrap();

        let mut seeded = record::WorkspaceRecord::from_resolved(&workspace);
        seeded.rimz_bin = Some(PathBuf::from("/opt/rimz/bin/rimz"));
        seeded.rimz_build = Some("build-seed".to_owned());
        seeded.host_pid_ns = crate::proc::pid_namespace_id()
            .map(ToOwned::to_owned)
            .or_else(|| Some("pid-ns-seed".to_owned()));
        seeded.pins = crate::ids::RoomLogins::from([
            (claude.clone(), work.clone()),
            (codex.clone(), personal.clone()),
        ]);
        seeded.remote_control_off = BTreeSet::from([claude.clone()]);
        seeded.agent_shell = Some(record::AgentShell {
            name: "zsh".into(),
            path: "/usr/bin/zsh".into(),
        });
        seeded.terminal_path = Some("/seed/bin:/usr/bin".to_owned());
        seeded.skipped = vec![record::SkippedSetting {
            setting: "agents.shell".to_owned(),
            message: "seeded skip".to_owned(),
        }];
        record::write(&paths, &seeded).unwrap();

        let mut expected = seeded.clone();
        match case {
            "set_terminal_path" => {
                store
                    .set_terminal_path(&workspace, Some("/new/bin".to_owned()))
                    .unwrap();
                expected.terminal_path = Some("/new/bin".to_owned());
            }
            "set_skipped_settings" => {
                store
                    .set_skipped_settings(&workspace, new_skipped.clone())
                    .unwrap();
                expected.skipped = new_skipped.clone();
            }
            "switch_room_login" => {
                store.switch_room_login(&workspace, &claude, &team).unwrap();
                expected.pins.insert(claude.clone(), team.clone());
            }
            "unpin_room_logins" => {
                store.unpin_room_logins(&workspace, [&codex]).unwrap();
                expected.pins.remove(&codex);
            }
            "pin_room_logins" => {
                let extra = crate::ids::RoomLogins::from([(pi.clone(), ops.clone())]);
                store.pin_room_logins(&workspace, &extra).unwrap();
                expected.pins.insert(pi.clone(), ops.clone());
            }
            "set_room_birth_settings" => {
                let off = BTreeSet::from([codex.clone()]);
                store
                    .set_room_birth_settings(&workspace, off.clone(), Some(bash.clone()))
                    .unwrap();
                expected.remote_control_off = off;
                expected.agent_shell = Some(bash.clone());
            }
            "rewrite_workspace_identity" => {
                seeded.session_name = "stale-session".to_owned();
                record::write(&paths, &seeded).unwrap();
                store.rewrite_workspace_identity(&workspace).unwrap();
            }
            _ => unreachable!(),
        }

        let actual = record::read(&paths.workspace_record).unwrap();
        expected.updated_at = actual.updated_at;
        assert_eq!(actual, expected, "{case}");
    }
}

#[test]
fn workspace_record_writers_preserve_or_refresh_identity_by_role() {
    let claude = AgentKind::new_unchecked("claude");
    let codex = AgentKind::new_unchecked("codex");
    let pi = AgentKind::new_unchecked("pi");
    let work: crate::ids::LoginName = "work".parse().unwrap();
    let personal: crate::ids::LoginName = "personal".parse().unwrap();
    let team: crate::ids::LoginName = "team".parse().unwrap();
    let ops: crate::ids::LoginName = "ops".parse().unwrap();
    let bash = record::AgentShell {
        name: "bash".into(),
        path: "/bin/bash".into(),
    };
    let new_skipped = vec![record::SkippedSetting {
        setting: "agents.mode".to_owned(),
        message: "replaced skip".to_owned(),
    }];

    for case in [
        "set_terminal_path",
        "set_skipped_settings",
        "switch_room_login",
        "unpin_room_logins",
        "pin_room_logins",
        "set_room_birth_settings",
        "record_workspace",
        "record_workspace_renamed_session",
        "record_room_bin",
        "rewrite_workspace_identity",
    ] {
        for scenario in ["same_project_linked_worktree", "moved_project", "no_prior"] {
            if matches!(
                case,
                "record_workspace_renamed_session"
                    | "record_room_bin"
                    | "rewrite_workspace_identity"
            ) && scenario != "same_project_linked_worktree"
            {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let project = dir.path().join("project");
            let linked_wt = dir.path().join("linked-worktree");
            let moved_project = dir.path().join("moved-project");
            std::fs::create_dir_all(&project).unwrap();
            std::fs::create_dir_all(&linked_wt).unwrap();
            std::fs::create_dir_all(&moved_project).unwrap();

            let base_ws = WorkspaceResolver::resolve(&project, None).unwrap();
            let paths = StatePaths::under(base_ws.workspace_id.clone(), dir.path()).unwrap();
            let runtime = RuntimePaths::under(base_ws.workspace_id.clone(), dir.path()).unwrap();
            let store = Store::open(paths.clone(), runtime).unwrap();

            let mut seeded = record::WorkspaceRecord::from_resolved(&base_ws);
            seeded.session_name = "recorded-session".to_owned();
            seeded.rimz_bin = Some(PathBuf::from("/opt/rimz/bin/rimz"));
            seeded.rimz_build = Some("build-seed".to_owned());
            seeded.host_pid_ns = crate::proc::pid_namespace_id()
                .map(ToOwned::to_owned)
                .or_else(|| Some("pid-ns-seed".to_owned()));
            seeded.pins = crate::ids::RoomLogins::from([
                (claude.clone(), work.clone()),
                (codex.clone(), personal.clone()),
            ]);
            seeded.remote_control_off = BTreeSet::from([claude.clone()]);
            seeded.agent_shell = Some(record::AgentShell {
                name: "zsh".into(),
                path: "/usr/bin/zsh".into(),
            });
            seeded.terminal_path = Some("/seed/bin:/usr/bin".to_owned());
            seeded.skipped = vec![record::SkippedSetting {
                setting: "agents.shell".to_owned(),
                message: "seeded skip".to_owned(),
            }];
            if scenario != "no_prior" {
                record::write(&paths, &seeded).unwrap();
            }

            let mut caller = base_ws.clone();
            match scenario {
                "same_project_linked_worktree" => {
                    caller.worktree_root = linked_wt.clone();
                    caller.session_name = if case == "record_workspace" {
                        "recorded-session".to_owned()
                    } else {
                        "caller-session".to_owned()
                    };
                }
                "moved_project" => {
                    caller.project_root = moved_project.clone();
                    caller.worktree_root = moved_project.clone();
                    caller.session_name = "moved-session".to_owned();
                }
                "no_prior" => {
                    caller.worktree_root = linked_wt.clone();
                    caller.session_name = "fresh-session".to_owned();
                }
                _ => unreachable!(),
            }

            let rimz_bin_file = dir.path().join("rimz-next");
            std::fs::write(&rimz_bin_file, b"bin").unwrap();

            match case {
                "set_terminal_path" => {
                    store
                        .set_terminal_path(&caller, Some("/new/bin".to_owned()))
                        .unwrap();
                }
                "set_skipped_settings" => {
                    store
                        .set_skipped_settings(&caller, new_skipped.clone())
                        .unwrap();
                }
                "switch_room_login" => {
                    store.switch_room_login(&caller, &claude, &team).unwrap();
                }
                "unpin_room_logins" => {
                    if scenario == "no_prior" {
                        continue;
                    }
                    store.unpin_room_logins(&caller, [&codex]).unwrap();
                }
                "pin_room_logins" => {
                    let extra = crate::ids::RoomLogins::from([(pi.clone(), ops.clone())]);
                    store.pin_room_logins(&caller, &extra).unwrap();
                }
                "set_room_birth_settings" => {
                    let off = BTreeSet::from([codex.clone()]);
                    store
                        .set_room_birth_settings(&caller, off, Some(bash.clone()))
                        .unwrap();
                }
                "record_workspace" | "record_workspace_renamed_session" => {
                    store.record_workspace(&caller).unwrap();
                }
                "record_room_bin" => {
                    store
                        .record_room_bin_with_host_ns(
                            &caller,
                            rimz_bin_file.clone(),
                            "build-next".to_owned(),
                            false,
                        )
                        .unwrap();
                }
                "rewrite_workspace_identity" => {
                    store.rewrite_workspace_identity(&caller).unwrap();
                }
                _ => unreachable!(),
            }

            let actual = record::read(&paths.workspace_record).unwrap();
            let context = format!("{case}/{scenario}");
            match scenario {
                "same_project_linked_worktree" => match case {
                    "record_room_bin" | "rewrite_workspace_identity" => {
                        assert_eq!(actual.worktree_root, Some(linked_wt), "{context}");
                        assert_eq!(actual.session_name, "caller-session", "{context}");
                        assert_eq!(actual.pins, seeded.pins, "{context}");
                    }
                    "record_workspace_renamed_session" => {
                        assert_eq!(actual.worktree_root, Some(project), "{context}");
                        assert_eq!(actual.session_name, "caller-session", "{context}");
                        assert_eq!(actual.pins, seeded.pins, "{context}");
                    }
                    _ => {
                        assert_eq!(actual.worktree_root, Some(project), "{context}");
                        assert_eq!(actual.session_name, "recorded-session", "{context}");
                        assert_eq!(actual.project_root, seeded.project_root, "{context}");
                        assert_eq!(actual.root_class, seeded.root_class, "{context}");
                    }
                },
                "moved_project" => {
                    assert_eq!(actual.project_root, moved_project, "{context}");
                    assert_eq!(actual.worktree_root, Some(moved_project), "{context}");
                    assert_eq!(actual.session_name, "moved-session", "{context}");
                    assert_eq!(actual.rimz_bin, seeded.rimz_bin, "{context}");
                }
                "no_prior" => {
                    assert_eq!(actual.worktree_root, Some(linked_wt), "{context}");
                    assert_eq!(actual.session_name, "fresh-session", "{context}");
                }
                _ => unreachable!(),
            }
        }
    }
}

#[test]
fn room_logins_freeze_at_birth_and_survive_a_generic_rerecord() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let workspace = WorkspaceResolver::resolve(&project, None).expect("workspace");
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state");
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    let logins = crate::ids::RoomLogins::from([(
        crate::ids::AgentKind::new_unchecked("claude"),
        "work".parse().expect("login name"),
    )]);

    store
        .pin_room_logins(&workspace, &logins)
        .expect("freeze accounts");
    store
        .record_workspace(&workspace)
        .expect("generic rerecord preserves accounts");
    assert_eq!(
        record::read(&paths.workspace_record)
            .expect("read record")
            .pins,
        logins.clone()
    );

    store
        .pin_room_logins(&workspace, &logins)
        .expect("the same selection is a no-op");
    let other = crate::ids::RoomLogins::from([(
        crate::ids::AgentKind::new_unchecked("claude"),
        "personal".parse().expect("login name"),
    )]);
    assert!(matches!(
        store.pin_room_logins(&workspace, &other),
        Err(StoreErr::RoomLoginsFrozen { .. })
    ));

    store
        .reset_records_keeping_logins()
        .expect("recovery reset");
    assert_eq!(
        record::read(&paths.workspace_record)
            .expect("read record")
            .pins,
        logins.clone()
    );
    store.reset_records(false).expect("soft reset");
    assert_eq!(
        record::read(&paths.workspace_record)
            .expect("read record")
            .pins,
        crate::ids::RoomLogins::new()
    );
    store
        .pin_room_logins(&workspace, &other)
        .expect("reset unfreezes the selection");
}

#[test]
fn skipped_settings_are_replaced_preserved_and_reset_with_the_room() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    store.record_workspace(&workspace).unwrap();
    let skipped = vec![record::SkippedSetting {
        setting: "agents.shell".to_owned(),
        message: "fix the shell".to_owned(),
    }];
    let read = || record::read(&paths.workspace_record).unwrap().skipped;
    store
        .set_skipped_settings(&workspace, skipped.clone())
        .unwrap();
    assert_eq!(read(), skipped);
    store.record_workspace(&workspace).unwrap();
    assert_eq!(read(), skipped);
    let bin = dir.path().join("builds/build/rimz");
    crate::disk::atomic::write_executable_bytes_atomically(&bin, b"build").unwrap();
    store
        .record_room_bin(&workspace, bin, "build".to_owned())
        .unwrap();
    assert_eq!(read(), skipped);
    store.reset_records_keeping_logins().unwrap();
    assert_eq!(read(), skipped);
    store.set_skipped_settings(&workspace, Vec::new()).unwrap();
    assert!(read().is_empty());
    store.set_skipped_settings(&workspace, skipped).unwrap();
    store.reset_records(false).unwrap();
    assert!(read().is_empty());
}

#[test]
fn agent_shell_and_terminal_path_survive_rerecords_and_recovery_but_not_reset() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let workspace = WorkspaceResolver::resolve(&project, None).unwrap();
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();
    let shell = record::AgentShell {
        name: "bash".into(),
        path: "/usr/bin/bash".into(),
    };
    let terminal_path = "/home/u/.local/bin:/usr/bin".to_owned();
    let mut recorded = record::WorkspaceRecord::from_resolved(&workspace);
    recorded.agent_shell = Some(shell.clone());
    recorded.terminal_path = Some(terminal_path.clone());
    record::write(&paths, &recorded).unwrap();
    let read = || {
        let record = record::read(&paths.workspace_record).unwrap();
        (record.agent_shell, record.terminal_path)
    };

    let mut actual = Vec::new();
    store.record_workspace(&workspace).unwrap();
    actual.push(read());
    store.set_skipped_settings(&workspace, Vec::new()).unwrap();
    actual.push(read());
    store
        .pin_room_logins(&workspace, &crate::ids::RoomLogins::new())
        .unwrap();
    actual.push(read());
    let bin = dir.path().join("builds/build/rimz");
    crate::disk::atomic::write_executable_bytes_atomically(&bin, b"build").unwrap();
    store
        .record_room_bin(&workspace, bin, "build".to_owned())
        .unwrap();
    actual.push(read());
    store
        .set_room_birth_settings(&workspace, BTreeSet::new(), Some(shell.clone()))
        .unwrap();
    actual.push(read());
    store.reset_records_keeping_logins().unwrap();
    actual.push(read());
    store.reset_records(false).unwrap();
    actual.push(read());
    let kept = (Some(shell), Some(terminal_path));
    assert_eq!(
        actual,
        [
            kept.clone(),
            kept.clone(),
            kept.clone(),
            kept.clone(),
            kept.clone(),
            kept,
            (None, None)
        ]
    );
}

#[test]
fn remote_control_off_survives_rerecords_and_recovery_but_not_reset() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let workspace = WorkspaceResolver::resolve(&project, None).expect("workspace");
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state");
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    let off = BTreeSet::from([AgentKind::new_unchecked("claude")]);
    let read_off = || {
        record::read(&paths.workspace_record)
            .unwrap()
            .remote_control_off
    };

    store
        .set_room_birth_settings(&workspace, off.clone(), None)
        .expect("record waiver");
    assert_eq!(read_off(), off);
    store
        .record_workspace(&workspace)
        .expect("generic rerecord");
    assert_eq!(read_off(), off);
    let bin = dir.path().join("builds/build/rimz");
    crate::disk::atomic::write_executable_bytes_atomically(&bin, b"build").expect("write build");
    store
        .record_room_bin(&workspace, bin, "build".to_owned())
        .expect("owner rerecord");
    assert_eq!(read_off(), off);
    store
        .reset_records_keeping_logins()
        .expect("recovery reset");
    assert_eq!(read_off(), off);

    store.reset_records(false).expect("soft reset");
    assert!(read_off().is_empty());
    store
        .set_room_birth_settings(&workspace, off.clone(), None)
        .expect("record waiver again");
    store
        .set_room_birth_settings(&workspace, BTreeSet::new(), None)
        .expect("a later start clears the waiver");
    assert!(read_off().is_empty());
}

#[test]
fn launch_batch_stamps_room_logins_over_caller_values() {
    if account_test_home("store::writer::tests::launch_batch_stamps_room_logins_over_caller_values")
    {
        return;
    }
    std::fs::write(crate::config::MachineConfig::config_path(), "[accounts.claude.work]\nhome = \"/srv/claude-work\"\n[accounts.codex.work]\nhome = \"/srv/codex-work\"\n[accounts.use]\ncodex = \"work\"\n").unwrap();
    for recorded in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = WorkspaceResolver::resolve(dir.path(), None).expect("workspace");
        let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state");
        let runtime =
            RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime");
        let store = Store::open(paths.clone(), runtime).expect("open store");
        let work = "work".parse::<crate::ids::LoginName>().expect("login name");
        if recorded {
            let logins =
                crate::ids::RoomLogins::from([(AgentKind::new_unchecked("claude"), work.clone())]);
            store
                .pin_room_logins(&workspace, &logins)
                .expect("freeze accounts");
        }
        let requests = ["claude", "codex"].map(|kind| {
            let mut request = launch_request(kind, AgentLaunchName::Mint);
            request.kind = AgentKind::new_unchecked(kind);
            request.launch.login = Some("caller".parse().expect("login name"));
            request
        });
        let batch = store
            .begin_agent_launch_batch(
                &requests,
                AgentLaunchScope {
                    session_name: "rimz-test".to_owned(),
                    cwd: dir.path().to_path_buf(),
                    branch: None,
                    description: None,
                },
            )
            .expect("begin launch batch");
        let agents = snapshot::catch_up_rollup(&paths).expect("rollup").agents;
        for identity in &batch.identities {
            let expected = (identity.kind.as_str() == "codex" || recorded).then_some(work.clone());
            assert_eq!(identity.launch.login, expected);
            let agent = agents
                .iter()
                .find(|agent| agent.agent_id == identity.agent_id)
                .expect("launched row");
            assert_eq!(agent.login, expected);
            let restored: AgentState =
                serde_json::from_value(serde_json::to_value(agent).expect("serialize row"))
                    .expect("deserialize row");
            assert_eq!(restored.login, expected);
        }
    }
}

#[test]
fn a_corrupt_workspace_record_refuses_a_rerecord_rather_than_clearing_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let workspace = WorkspaceResolver::resolve(&project, None).expect("workspace");
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state");
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    store.record_workspace(&workspace).expect("seed record");
    std::fs::write(&paths.workspace_record, b"{ truncated").expect("corrupt record");

    assert!(matches!(
        store.record_workspace(&workspace),
        Err(StoreErr::WorkspaceRecord(_))
    ));
}

#[test]
fn record_workspace_republishes_only_when_snapshot_record_fields_change() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first_project = dir.path().join("first-project");
    let second_project = dir.path().join("second-project");
    std::fs::create_dir_all(&first_project).expect("first project dir");
    std::fs::create_dir_all(&second_project).expect("second project dir");
    let first = WorkspaceResolver::resolve(&first_project, None).expect("first workspace");
    let second = WorkspaceResolver::resolve(&second_project, None).expect("second workspace");
    let paths = StatePaths::under(first.workspace_id.clone(), dir.path()).expect("state");
    let runtime = RuntimePaths::under(first.workspace_id.clone(), dir.path()).expect("runtime");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    let paths = store.paths().clone();

    store
        .record_workspace(&first)
        .expect("record first workspace");
    let initial_bytes =
        std::fs::read(paths.latest_snapshot().unwrap()).expect("initial latest snapshot");
    let initial: snapshot::SidebarSnapshot =
        serde_json::from_slice(&initial_bytes).expect("parse initial snapshot");
    assert_eq!(initial.display_name, "first-project");

    store
        .record_workspace(&first)
        .expect("re-record identical workspace");
    assert_eq!(
        std::fs::read(paths.latest_snapshot().unwrap()).expect("unchanged latest snapshot"),
        initial_bytes,
        "an identical record must not republish latest.json",
    );

    store
        .record_workspace(&second)
        .expect("record changed workspace");
    let changed_bytes =
        std::fs::read(paths.latest_snapshot().unwrap()).expect("changed latest snapshot");
    let changed: snapshot::SidebarSnapshot =
        serde_json::from_slice(&changed_bytes).expect("parse changed snapshot");
    assert_eq!(changed.display_name, "second-project");
    assert_eq!(
        changed.project_root.as_deref(),
        Some(second.project_root.as_path())
    );
    assert!(
        !paths.events_log.exists(),
        "record-only publication must not need an event"
    );
}

#[test]
fn rotate_event_log_writes_carryover_before_archiving_active_log() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).expect("runtime paths");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    let mut message = MessageRecord::new(
        workspace_id.clone(),
        &agent_state("claude", "sess-resume", Some("lucid-atlas")),
        "continue".to_owned(),
        DeliveryGate::Resume,
    );
    message.status = MessageStatus::Delivered;
    event_log::append(
        &paths.events_log,
        &EventEnvelope::message_event(&message, "rimz-test", MessageEventMethod::Delivered, None),
    )
    .expect("seed resume event");

    let rotate_called = Cell::new(false);
    store
        .rotate_event_log_with(1, None, |events_log, archive_dir, min_bytes| {
            rotate_called.set(true);
            assert!(
                paths.agents_carryover.exists(),
                "rotation must persist carryover before archiving the only active-log copy"
            );
            let carryover = read_test_carryover(&paths.agents_carryover);
            assert_eq!(
                carryover.resume_outcomes.len(),
                1,
                "rotation carryover must include terminal resume outcomes"
            );
            event_log::rotate(events_log, archive_dir, min_bytes)
        })
        .expect("rotate event log");

    assert!(rotate_called.get(), "test rotate hook should run");
}

#[test]
fn rotation_persists_generation_before_archive_prune_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).expect("runtime paths");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    let paths = store.paths().clone();
    event_log::append(
        &paths.events_log,
        &EventEnvelope::new(
            workspace_id,
            "rimz-test",
            "test",
            "test",
            "test.event",
            json!({}),
        ),
    )
    .expect("seed event");
    snapshot::rebuild(&paths).expect("seed pre-rotation cache");

    let error = store
        .rotate_event_log_with(
            1,
            Some(Duration::ZERO),
            |events_log, archive_dir, min_bytes| {
                let outcome = event_log::rotate(events_log, archive_dir, min_bytes)?;
                std::fs::remove_dir_all(archive_dir).expect("remove archive dir");
                std::fs::write(archive_dir, b"prune trap").expect("create archive prune trap");
                Ok(outcome)
            },
        )
        .expect_err("archive prune trap fails after rotation");
    assert!(
        error
            .to_string()
            .contains(&paths.events_archive_dir.display().to_string())
    );

    let cache: serde_json::Value = serde_json::from_slice(
        &std::fs::read(paths.rollup_cache().unwrap())
            .expect("rebuilt rollup cache survives prune error"),
    )
    .expect("parse rollup cache");
    assert_eq!(
        cache["extent"]["offset"], 0,
        "cache describes fresh active log"
    );
    assert_eq!(snapshot::lifecycle_log_generation(&paths), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn rotation_carryover_keeps_live_and_recently_ended_agents() {
    use crate::agents::{AgentLifecycleObservation, LifecycleSignal};

    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime_paths =
        RuntimePaths::under(workspace_id.clone(), dir.path()).expect("runtime paths");
    let store = Store::open(paths.clone(), runtime_paths).expect("open store");
    let kind = AgentKind::new_unchecked("claude");
    let launch = |agent_id: &str, name: &str, pid| {
        EventEnvelope::agent_launched(
            workspace_id.clone(),
            "rimz-test",
            &kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from(agent_id),
                launch_id: None,
                agent_name: name.to_owned(),
                agent_name_explicit: false,
                launch: LaunchParams::default(),
                state: crate::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: Some(runtime::process_owner(
                    RuntimeOwnerKind::Agent,
                    agent_id,
                    pid,
                )),
                worktree_path: Some(dir.path().to_string_lossy().into_owned()),
                worktree_branch: Some("main".to_owned()),
                prompt: Some("boot".to_owned()),
                description: None,
            },
        )
    };
    event_log::append(
        &paths.events_log,
        &launch("sess-live", "lucid-atlas", std::process::id()),
    )
    .expect("append live launch");
    event_log::append(
        &paths.events_log,
        &launch("sess-dead", "solid-lumen", u32::MAX),
    )
    .expect("append dead launch");
    event_log::append(
        &paths.events_log,
        &EventEnvelope::agent_lifecycle(
            workspace_id.clone(),
            "rimz-test",
            "claude",
            "ReapedDead",
            &AgentLifecycleObservation::new(
                Some(AgentSessionId::from("sess-dead")),
                LifecycleSignal::Ended,
            ),
        ),
    )
    .expect("append end observation");

    store.rotate_event_log(1, None).expect("rotate event log");

    let carryover = read_test_carryover(&paths.agents_carryover);
    let ids: Vec<&str> = carryover
        .agents
        .iter()
        .map(|agent| agent.agent_id.as_str())
        .collect();
    assert!(
        ids.contains(&"sess-live"),
        "live-owner agent must survive rotation carryover: {ids:?}"
    );
    assert!(
        ids.contains(&"sess-dead"),
        "recent ended identity must survive rotation carryover: {ids:?}"
    );
    assert!(
        carryover
            .agents
            .iter()
            .any(|agent| agent.agent_id == "sess-dead" && agent.ended_at.is_some())
    );
}

#[test]
fn prune_carryover_drops_old_agents_without_live_owner() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id, dir.path()).expect("runtime paths");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    let mut old = agent_state("claude", "old", Some("lucid-atlas"));
    old.last_seen = jiff::Timestamp::now() - Duration::from_secs(30 * 86_400);
    old.last_activity = old.last_seen;
    old.ended_at = Some(old.last_seen);
    let fresh = agent_state("claude", "fresh", Some("solid-lumen"));
    write_test_carryover(&paths.agents_carryover, vec![old, fresh]);

    let removed = store
        .prune_carryover(Duration::from_secs(14 * 86_400))
        .expect("prune carryover");

    assert_eq!(removed, 1);
    let carryover = read_test_carryover(&paths.agents_carryover);
    let ids: Vec<&str> = carryover
        .agents
        .iter()
        .map(|agent| agent.agent_id.as_str())
        .collect();
    assert_eq!(ids, vec!["fresh"]);
}

#[test]
fn rotation_carryover_drops_consumed_launch_tombstones() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).expect("runtime paths");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    let kind = AgentKind::new_unchecked("claude");
    event_log::append(
        &paths.events_log,
        &EventEnvelope::agent_launched(
            workspace_id.clone(),
            "rimz-test",
            &kind,
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: AgentSessionId::from("launch_a"),
                launch_id: None,
                agent_name: "lucid-atlas".to_owned(),
                agent_name_explicit: false,
                launch: LaunchParams::default(),
                state: crate::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(dir.path().to_string_lossy().into_owned()),
                worktree_branch: Some("main".to_owned()),
                prompt: Some("boot".to_owned()),
                description: None,
            },
        ),
    )
    .expect("append launch");
    event_log::append(
        &paths.events_log,
        &EventEnvelope::new(
            workspace_id,
            "rimz-test",
            "claude",
            "agent-hook",
            "agent.lifecycle",
            json!({
                "agent_id": "real-session",
                "agent_name": "lucid-atlas",
                "signal": { "signal": "registered" },
            }),
        ),
    )
    .expect("append lifecycle");

    store.rotate_event_log(1, None).expect("rotate event log");

    let carryover = std::fs::read_to_string(&paths.agents_carryover).expect("read carryover");
    assert!(carryover.contains("real-session"));
    assert!(
        !carryover.contains("consumed_launches"),
        "launch replay tombstones are active-log state and must not grow across rotations"
    );
}

#[test]
fn launch_identity_allocation_rejects_explicit_live_name_or_session_prefix() {
    let agents: snapshot::AgentRollup = vec![
        agent_state("claude", "sess-live-alpha", Some("lucid-atlas")),
        agent_state("claude", "prefix-session", Some("solid-lumen")),
    ]
    .into();
    let duplicate = AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("launch_a"),
        name: AgentLaunchName::Explicit("lucid-atlas".to_owned()),
        launch: LaunchParams::default(),
        run_id: None,
        prompt: None,
    };
    let prefix = AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("launch_b"),
        name: AgentLaunchName::Explicit("prefix".to_owned()),
        launch: LaunchParams::default(),
        run_id: None,
        prompt: None,
    };

    assert!(
        allocate_agent_launch_identities(
            &[duplicate],
            &agents,
            &crate::agents::RoomAccounts::default()
        )
        .is_err()
    );
    assert!(
        allocate_agent_launch_identities(
            &[prefix],
            &agents,
            &crate::agents::RoomAccounts::default()
        )
        .is_err()
    );
}

#[test]
fn soft_launch_name_falls_back_when_it_collides() {
    let agents = vec![agent_state(
        "claude",
        "sess-live-alpha",
        Some("lucid-atlas"),
    )]
    .into();
    let request = AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from("launch_a"),
        name: AgentLaunchName::Soft("lucid-atlas".to_owned()),
        launch: LaunchParams::default(),
        run_id: None,
        prompt: None,
    };

    let identities = allocate_agent_launch_identities(
        &[request],
        &agents,
        &crate::agents::RoomAccounts::default(),
    )
    .unwrap();

    assert_eq!(identities.len(), 1);
    assert_ne!(identities[0].name, "lucid-atlas");
    assert!(crate::agents::petname::valid_agent_name(
        &identities[0].name
    ));
}

#[test]
fn launch_identity_tracks_explicit_name_provenance() {
    let agents = Vec::new().into();
    let requests = [
        launch_request(
            "launch_explicit",
            AgentLaunchName::Explicit("writer".to_owned()),
        ),
        launch_request("launch_soft", AgentLaunchName::Soft("docs".to_owned())),
        launch_request("launch_mint", AgentLaunchName::Mint),
    ];

    let identities = allocate_agent_launch_identities(
        &requests,
        &agents,
        &crate::agents::RoomAccounts::default(),
    )
    .unwrap();

    assert_eq!(identities[0].name, "writer");
    assert!(identities[0].name_explicit);
    assert_eq!(identities[1].name, "docs");
    assert!(!identities[1].name_explicit);
    assert!(crate::agents::petname::valid_agent_name(
        &identities[2].name
    ));
    assert!(!identities[2].name_explicit);
}

fn launch_request(id: &str, name: AgentLaunchName) -> AgentLaunchRequest {
    AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: AgentKind::new_unchecked("claude"),
        agent_id: AgentSessionId::from(id),
        name,
        launch: LaunchParams::default(),
        run_id: None,
        prompt: None,
    }
}

fn agent_state(kind: &str, id: &str, name: Option<&str>) -> AgentState {
    let now = jiff::Timestamp::now();
    AgentState {
        name: name.map(ToOwned::to_owned),
        kind_ordinal: Some(1),
        ..crate::testkit::agent_state(kind, id, now)
    }
}

#[test]
fn swap_reservations_keep_the_agent_and_refuse_what_cannot_stand() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let store = Store::open(
        StatePaths::under(id.clone(), dir.path()).unwrap(),
        RuntimePaths::under(id, dir.path()).unwrap(),
    )
    .unwrap();
    let scope = AgentLaunchScope {
        session_name: "session".into(),
        cwd: dir.path().into(),
        branch: None,
        description: None,
    };
    let pane = |raw| crate::ids::PaneId::parse(raw).unwrap();
    let audit_row = |key: &str| {
        store
            .runtime_projection(crate::store::runtime::RuntimeScope::Audit)
            .unwrap()
            .agents
            .into_iter()
            .find(|agent| agent.agent_id == key)
            .unwrap_or_else(|| panic!("row {key}"))
    };
    let first = store
        .begin_agent_launch_batch(
            &[launch_request(
                "launch_a",
                AgentLaunchName::Explicit("coder".into()),
            )],
            scope.clone(),
        )
        .unwrap();
    store
        .bind_agent_launch(
            first.single_identity().unwrap(),
            "session",
            dir.path(),
            &pane("tmux:%1"),
            None,
        )
        .unwrap();
    let out_dir = store.inner.paths.out_reader_dir(Some("coder"));
    std::fs::create_dir_all(&out_dir).unwrap();
    let source = audit_row("launch_a");

    let swap = store
        .begin_agent_swap(
            &source,
            &launch_request("launch_b", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap();
    let reserved = swap.single_identity().unwrap();
    assert_eq!(reserved.agent_id, "launch_b");
    assert_eq!(reserved.launch_id(), "launch_a");
    assert_eq!(reserved.name, "coder");
    assert!(reserved.name_explicit);
    assert_eq!(reserved.launch.epoch, Some(1));
    assert!(
        out_dir.is_dir(),
        "a same-agent swap keeps the handle's dirs"
    );
    assert_eq!(audit_row("launch_b").name.as_deref(), Some("coder"));

    let before = store.read_events().unwrap().len();
    let in_flight = store
        .begin_agent_swap(
            &source,
            &launch_request("launch_c", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap_err();
    assert!(
        matches!(&in_flight, StoreErr::SwapInFlight { agent } if agent == "coder"),
        "{in_flight}"
    );
    assert_eq!(store.read_events().unwrap().len(), before);

    assert_eq!(
        store.abort_agent_swap(reserved, &scope).unwrap(),
        SwapAbort::Aborted
    );
    let late = store
        .bind_agent_launch(reserved, "session", dir.path(), &pane("tmux:%2"), None)
        .unwrap_err()
        .to_string();
    assert!(
        late.contains("was cancelled or failed before its replacement bound"),
        "{late}"
    );

    let swap = store
        .begin_agent_swap(
            &source,
            &launch_request("launch_c", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap();
    let reserved = swap.single_identity().unwrap();
    assert_eq!(
        reserved.launch.epoch,
        Some(2),
        "a failed reservation still counts"
    );
    store
        .bind_agent_launch(reserved, "session", dir.path(), &pane("tmux:%3"), None)
        .unwrap();
    let before = store.read_events().unwrap().len();
    assert_eq!(
        store.abort_agent_swap(reserved, &scope).unwrap(),
        SwapAbort::Bound
    );
    assert_eq!(store.read_events().unwrap().len(), before);

    let replaced = store
        .begin_agent_swap(
            &source,
            &launch_request("launch_d", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap_err();
    assert!(
        matches!(&replaced, StoreErr::SwapNotHolder { agent } if agent == "coder"),
        "{replaced}"
    );
    let holder = audit_row("launch_c");
    let next = store
        .begin_agent_swap(
            &holder,
            &launch_request("launch_d", AgentLaunchName::Mint),
            scope,
        )
        .unwrap();
    assert_eq!(next.single_identity().unwrap().launch.epoch, Some(3));
}

#[test]
fn an_attach_is_refused_once_its_reservation_failed_unless_it_already_stood() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let store = Store::open(
        StatePaths::under(id.clone(), dir.path()).unwrap(),
        RuntimePaths::under(id, dir.path()).unwrap(),
    )
    .unwrap();
    let scope = AgentLaunchScope {
        session_name: "session".into(),
        cwd: dir.path().into(),
        branch: None,
        description: None,
    };
    let kind = AgentKind::new_unchecked("codex");
    let attach = |epoch: Option<u32>, pane: &str| {
        store.attach_agent_pane(
            &kind,
            &"sess-a".into(),
            Some(&"launch_a".into()),
            &crate::ids::LoginName::default(),
            "session",
            &crate::ids::PaneId::parse(pane).unwrap(),
            runtime::current_process_owner(RuntimeOwnerKind::Agent, "sess-a"),
            None,
            None,
            Some(&LaunchParams {
                epoch,
                ..LaunchParams::default()
            }),
        )
    };
    let source = || {
        let rows = store.audit_rows().unwrap();
        rows.iter()
            .find(|row| row.agent_id == "sess-a")
            .unwrap()
            .clone()
    };
    attach(None, "tmux:%1").unwrap();
    let reserve = |key: &str| {
        store
            .begin_agent_swap(
                &source(),
                &launch_request(key, AgentLaunchName::Mint),
                scope.clone(),
            )
            .unwrap()
    };
    let late = reserve("launch_b");
    let late = late.single_identity().unwrap();
    store.abort_agent_swap(late, &scope).unwrap();
    let before = source();
    let refused = attach(late.launch.epoch, "tmux:%2").unwrap_err();
    assert!(
        matches!(&refused, StoreErr::AgentLaunchIdentity(message)
            if message.contains("was cancelled or failed before its replacement bound")),
        "{refused}"
    );
    assert_eq!(source(), before, "the agent stays in its old pane");

    let stood = reserve("launch_c");
    let stood = stood.single_identity().unwrap();
    attach(stood.launch.epoch, "tmux:%3").unwrap();
    store
        .fail_agent_launch(stood, "session", dir.path())
        .unwrap();
    attach(stood.launch.epoch, "tmux:%3").unwrap();
}

#[test]
fn a_cancelled_or_abandoned_swap_frees_the_launch_and_cannot_bind_late() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let store = Store::open(
        StatePaths::under(id.clone(), dir.path()).unwrap(),
        RuntimePaths::under(id, dir.path()).unwrap(),
    )
    .unwrap();
    let scope = AgentLaunchScope {
        session_name: "session".into(),
        cwd: dir.path().into(),
        branch: None,
        description: None,
    };
    let pane = |raw| crate::ids::PaneId::parse(raw).unwrap();
    let audit_row = |key: &str| {
        store
            .runtime_projection(crate::store::runtime::RuntimeScope::Audit)
            .unwrap()
            .agents
            .into_iter()
            .find(|agent| agent.agent_id == key)
            .unwrap_or_else(|| panic!("row {key}"))
    };
    let first = store
        .begin_agent_launch_batch(
            &[launch_request(
                "launch_a",
                AgentLaunchName::Explicit("coder".into()),
            )],
            scope.clone(),
        )
        .unwrap();
    store
        .bind_agent_launch(
            first.single_identity().unwrap(),
            "session",
            dir.path(),
            &pane("tmux:%1"),
            None,
        )
        .unwrap();
    let source = audit_row("launch_a");

    let swap = store
        .begin_agent_swap(
            &source,
            &launch_request("launch_b", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap();
    let cancelled = swap.single_identity().unwrap();
    assert!(
        store
            .cancel_unbound_swap(&audit_row("launch_b"), "session", dir.path())
            .unwrap()
    );
    assert!(
        store
            .bind_agent_launch(cancelled, "session", dir.path(), &pane("tmux:%2"), None)
            .is_err()
    );
    assert_eq!(
        store.abort_agent_swap(cancelled, &scope).unwrap(),
        SwapAbort::Cancelled,
        "a reservation another writer failed first, with the old session still the agent"
    );

    let swap = store
        .begin_agent_swap(
            &source,
            &launch_request("launch_c", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap();
    let abandoned = swap.single_identity().unwrap();
    let early = store
        .begin_agent_swap(
            &source,
            &launch_request("launch_d", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap_err();
    assert!(matches!(early, StoreErr::SwapInFlight { .. }), "{early}");
    let later = jiff::Timestamp::now() + SWAP_RESERVATION_OPEN + std::time::Duration::from_secs(1);
    let swap = store
        .begin_agent_swap_with(
            &source,
            &launch_request("launch_d", AgentLaunchName::Mint),
            scope.clone(),
            || later,
        )
        .unwrap();
    assert_eq!(swap.single_identity().unwrap().launch.epoch, Some(3));
    assert!(
        audit_row("launch_c").session_over(),
        "the abandoned reservation is failed"
    );
    assert!(
        store
            .bind_agent_launch(abandoned, "session", dir.path(), &pane("tmux:%3"), None)
            .is_err(),
        "a late wrapper of the abandoned reservation cannot take the agent"
    );
    assert!(
        !audit_row("launch_a").replaced,
        "the old session is still the agent"
    );

    let bound = swap.single_identity().unwrap();
    store
        .bind_agent_launch(bound, "session", dir.path(), &pane("tmux:%4"), None)
        .unwrap();
    assert!(
        !store
            .cancel_unbound_swap(&audit_row("launch_d"), "session", dir.path())
            .unwrap()
    );
}

#[test]
fn a_swap_aborted_after_a_stop_ended_its_agent_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let store = Store::open(
        StatePaths::under(id.clone(), dir.path()).unwrap(),
        RuntimePaths::under(id, dir.path()).unwrap(),
    )
    .unwrap();
    let scope = AgentLaunchScope {
        session_name: "session".into(),
        cwd: dir.path().into(),
        branch: None,
        description: None,
    };
    let audit_row = |key: &str| {
        store
            .runtime_projection(crate::store::runtime::RuntimeScope::Audit)
            .unwrap()
            .agents
            .into_iter()
            .find(|agent| agent.agent_id == key)
            .unwrap_or_else(|| panic!("row {key}"))
    };
    let first = store
        .begin_agent_launch_batch(
            &[launch_request(
                "launch_a",
                AgentLaunchName::Explicit("coder".into()),
            )],
            scope.clone(),
        )
        .unwrap();
    store
        .bind_agent_launch(
            first.single_identity().unwrap(),
            "session",
            dir.path(),
            &crate::ids::PaneId::parse("tmux:%1").unwrap(),
            None,
        )
        .unwrap();
    let swap = store
        .begin_agent_swap(
            &audit_row("launch_a"),
            &launch_request("launch_b", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap();
    let reserved = swap.single_identity().unwrap();
    assert!(!store.swap_source_ended(reserved).unwrap());

    assert!(
        store
            .cancel_unbound_swap(&audit_row("launch_b"), "session", dir.path())
            .unwrap()
    );
    let mut end = crate::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from("launch_a")),
        crate::agents::LifecycleSignal::Ended,
    );
    end.launch_id = Some("launch_a".into());
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            WorkspaceId::from_project_root(dir.path()),
            "session",
            "claude",
            "SessionEnd",
            &end,
        ))
        .unwrap();
    assert!(audit_row("launch_a").session_over());

    assert!(store.swap_source_ended(reserved).unwrap());
    assert_eq!(
        store.abort_agent_swap(reserved, &scope).unwrap(),
        SwapAbort::Ended
    );
}

#[cfg(target_os = "linux")]
#[test]
fn record_room_bin_stamps_host_pid_ns_and_forces_publish_on_transition() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let workspace = WorkspaceResolver::resolve(&project, None).expect("workspace");
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state");
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime");
    let store = Store::open(paths.clone(), runtime).expect("open store");
    let bin = dir.path().join("builds/current/rimz");
    crate::disk::atomic::write_executable_bytes_atomically(&bin, b"rimz").expect("write bin");
    let current_ns = crate::proc::pid_namespace_id().expect("linux pid ns");

    let mut pre_upgrade = record::WorkspaceRecord::from_resolved(&workspace);
    pre_upgrade.rimz_bin = Some(bin.clone());
    pre_upgrade.rimz_build = Some("build-1".to_owned());
    pre_upgrade.host_pid_ns = None;
    record::write(&paths, &pre_upgrade).expect("seed pre-upgrade record");
    let latest = store.paths().latest_snapshot().expect("latest path");
    assert!(!latest.exists());

    store
        .record_room_bin(&workspace, bin.clone(), "build-1".to_owned())
        .expect("record room bin");
    let stamped = record::read(&paths.workspace_record).expect("read stamped record");
    assert_eq!(stamped.host_pid_ns.as_deref(), Some(current_ns));
    assert!(
        latest.exists(),
        "transitioning host_pid_ns must force snapshot publish on the same thread"
    );

    store
        .record_workspace(&workspace)
        .expect("record workspace");
    store
        .set_terminal_path(&workspace, Some("/usr/bin".to_owned()))
        .expect("set terminal path");
    let preserved = record::read(&paths.workspace_record).expect("read preserved record");
    assert_eq!(preserved.host_pid_ns.as_deref(), Some(current_ns));

    std::fs::remove_file(&latest).expect("remove latest");
    let mut stale = preserved;
    stale.host_pid_ns = Some(format!("{current_ns}9"));
    record::write(&paths, &stale).expect("write stale host_pid_ns");
    store
        .record_room_bin(&workspace, bin, "build-1".to_owned())
        .expect("refresh room bin");
    let refreshed = record::read(&paths.workspace_record).expect("read refreshed record");
    assert_eq!(refreshed.host_pid_ns.as_deref(), Some(current_ns));
    assert!(
        latest.exists(),
        "refreshing stale host_pid_ns must force snapshot publish"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn foreign_host_pid_ns_skips_reap_publish_rotation_and_retracts_boundary_snapshots() {
    let current_ns = crate::proc::pid_namespace_id().expect("linux pid ns");
    for (label, host_pid_ns) in [
        ("foreign_ns", Some(format!("{current_ns}9"))),
        ("pre_upgrade", None),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        let workspace = WorkspaceResolver::resolve(&project, None).expect("workspace");
        let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state");
        let runtime =
            RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime");
        let store = Store::open(paths.clone(), runtime).expect("open store");
        let latest = store.paths().latest_snapshot().expect("latest path");

        let mut live_obs = crate::agents::AgentLifecycleObservation::new(
            Some(AgentSessionId::from("host-agent")),
            crate::agents::LifecycleSignal::Registered,
        );
        live_obs.agent_pid = Some(std::process::id());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &live_obs,
            ))
            .expect("seed host agent");
        let initial_latest = std::fs::read(&latest).expect("initial latest.json");
        let dead_reap_stamp = store.paths().cache_dir.join("dead-reap.stamp");
        let _ = std::fs::remove_file(&dead_reap_stamp);

        let mut rec = record::WorkspaceRecord::from_resolved(&workspace);
        rec.rimz_bin = Some(PathBuf::from("/usr/bin/rimz"));
        rec.host_pid_ns = host_pid_ns;
        record::write(&paths, &rec).expect("write guarded workspace record");

        let mut dead_obs = crate::agents::AgentLifecycleObservation::new(
            Some(AgentSessionId::from("dead-root")),
            crate::agents::LifecycleSignal::Registered,
        );
        dead_obs.agent_pid = Some(u32::MAX);
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                "rimz-test",
                "claude",
                "SessionStart",
                &dead_obs,
            ))
            .expect("append dead-root");

        assert!(
            !dead_reap_stamp.exists(),
            "{label}: foreign observer must not claim dead-reap.stamp"
        );
        let events = store.read_events().expect("read events");
        assert!(
            events.iter().any(|e| matches!(
                e.kind(),
                crate::store::event::EventKind::AgentLifecycle(p)
                    if p.observation.agent_id.as_deref() == Some("dead-root")
            )),
            "{label}: durable event append must still land"
        );
        assert!(
            !events.iter().any(|e| matches!(
                e.kind(),
                crate::store::event::EventKind::AgentLifecycle(p)
                    if p.event_name.as_deref() == Some("ReapedDead")
            )),
            "{label}: foreign observer must not append ReapedDead"
        );
        assert_eq!(
            std::fs::read(&latest).expect("latest.json unchanged"),
            initial_latest,
            "{label}: foreign observer must not overwrite snapshots/latest.json"
        );

        let rotated = store.rotate_event_log(1, None).expect("rotate skipped");
        assert!(
            !rotated.rotation.is_rotated(),
            "{label}: foreign observer must skip log rotation"
        );

        let mut aged = agent_state("claude", "old-carryover", Some("old-carryover"));
        aged.last_seen = jiff::Timestamp::now() - Duration::from_secs(30 * 86_400);
        aged.last_activity = aged.last_seen;
        aged.ended_at = Some(aged.last_seen);
        write_test_carryover(&paths.agents_carryover, vec![aged]);
        let pruned = store
            .prune_carryover(Duration::from_secs(60))
            .expect("prune carryover");
        assert_eq!(
            pruned, 0,
            "{label}: foreign observer must skip carryover pruning at entry"
        );
        let retained_carryover = read_test_carryover(&paths.agents_carryover);
        assert_eq!(
            retained_carryover.agents.len(),
            1,
            "{label}: durable carryover must remain intact when maintenance is disallowed"
        );
        assert_eq!(
            std::fs::read(&latest).expect("latest.json unchanged after skipped prune"),
            initial_latest,
            "{label}: skipped carryover prune must leave latest.json untouched"
        );

        use std::io::Write as _;
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(&paths.events_log)
            .expect("open events.log for trailing corruption");
        log.write_all(b"corrupt-trailing-frame").unwrap();
        drop(log);
        let repaired = store.repair_event_log().expect("repair event log");
        assert!(repaired.truncated(), "{label}: corrupt tail truncated");
        assert!(
            !latest.exists(),
            "{label}: boundary mutation must leave latest.json retracted when maintenance disallowed"
        );
        assert!(
            !store.paths().checkpoint_publish_stamp().unwrap().exists(),
            "{label}: boundary mutation must leave publish.stamp retracted"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn set_room_birth_settings_refreshes_host_pid_ns_and_forces_publish() {
    let current_ns = crate::proc::pid_namespace_id().expect("Linux PID namespace");
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let workspace = WorkspaceResolver::resolve(&project, None).unwrap();
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();

    let mut rec = crate::workspace::record::WorkspaceRecord::from_resolved(&workspace);
    rec.rimz_bin = Some(PathBuf::from("/usr/bin/rimz"));
    rec.host_pid_ns = Some(format!("{current_ns}9"));
    crate::workspace::record::write(&paths, &rec).unwrap();

    store
        .set_room_birth_settings(&workspace, std::collections::BTreeSet::new(), None)
        .expect("set room birth settings");

    let updated = crate::workspace::record::read(&paths.workspace_record).unwrap();
    assert_eq!(
        updated.host_pid_ns.as_deref(),
        Some(current_ns),
        "host room birth settings must refresh host_pid_ns after container restart"
    );
    assert!(
        store.paths().latest_snapshot().unwrap().exists(),
        "host_pid_ns transition in set_room_birth_settings must publish latest.json"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn record_room_bin_preserves_host_pid_ns_when_unverified() {
    let current_ns = crate::proc::pid_namespace_id().expect("Linux PID namespace");
    let host_ns = format!("{current_ns}9");
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let bin = dir.path().join("rimz-bin");
    std::fs::write(&bin, b"rimz").unwrap();
    let workspace = WorkspaceResolver::resolve(&project, None).unwrap();
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths.clone(), runtime).unwrap();

    let mut rec = crate::workspace::record::WorkspaceRecord::from_resolved(&workspace);
    rec.rimz_bin = Some(bin.clone());
    rec.host_pid_ns = Some(host_ns.clone());
    crate::workspace::record::write(&paths, &rec).unwrap();

    store
        .record_room_bin_with_host_ns(&workspace, bin, "build-2".into(), false)
        .expect("record room bin without stamping host ns");

    let updated = crate::workspace::record::read(&paths.workspace_record).unwrap();
    assert_eq!(
        updated.host_pid_ns.as_deref(),
        Some(host_ns.as_str()),
        "unverified live-room re-record must preserve prior host_pid_ns"
    );
    assert_eq!(updated.rimz_build.as_deref(), Some("build-2"));
}

#[test]
fn checked_launch_batch_sees_committed_rows_and_a_refusal_appends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let scope = AgentLaunchScope {
        session_name: "session".into(),
        cwd: dir.path().to_owned(),
        branch: None,
        description: None,
    };
    store
        .begin_agent_launch_batch(
            &[launch_request("launch_a", AgentLaunchName::Mint)],
            scope.clone(),
        )
        .unwrap();
    let events = store.read_events().unwrap().len();

    let err = store
        .begin_agent_launch_batch_checked(
            &[launch_request("launch_b", AgentLaunchName::Mint)],
            scope,
            |rows, _| {
                let ids: Vec<&str> = rows.iter().map(|row| row.agent_id.as_str()).collect();
                Err(format!("held by {}", ids.join(", ")))
            },
        )
        .expect_err("a failing check refuses the batch");

    assert_eq!(err.to_string(), "held by launch_a");
    assert_eq!(store.read_events().unwrap().len(), events);
}

#[test]
fn append_truncates_unterminated_tail_before_writing_next_event() {
    use std::io::Write as _;

    for with_prefix in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let workspace_id = WorkspaceId::from_project_root(dir.path());
        let paths = StatePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap();
        let store = Store::open(paths, runtime).unwrap();
        let signal = |label: &str| SignalEventPayload {
            name: label.parse().unwrap(),
            payload: serde_json::Map::new(),
            source: crate::store::event::SignalSource::Cli,
        };

        if with_prefix {
            store.append_signal("session", signal("prior")).unwrap();
        } else {
            std::fs::create_dir_all(store.paths().events_log.parent().unwrap()).unwrap();
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&store.paths().events_log)
            .unwrap()
            .write_all(b"99 {\"partial\"")
            .unwrap();

        store.append_signal("session", signal("first")).unwrap();
        store.append_signal("session", signal("second")).unwrap();

        let events = store.read_events().unwrap();
        let expected = if with_prefix { 3 } else { 2 };
        assert_eq!(
            events.len(),
            expected,
            "with_prefix={with_prefix}: partial tail must not fuse with later appends"
        );
    }
}

#[test]
fn swap_and_cancel_failure_events_keep_only_their_scoped_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let id = WorkspaceId::from_project_root(dir.path());
    let store = Store::open(
        StatePaths::under(id.clone(), dir.path()).unwrap(),
        RuntimePaths::under(id, dir.path()).unwrap(),
    )
    .unwrap();
    let scope = AgentLaunchScope {
        session_name: "session".into(),
        cwd: dir.path().into(),
        branch: Some("feat/swap".into()),
        description: Some("swap description".into()),
    };
    let audit_row = |key: &str| {
        store
            .runtime_projection(crate::store::runtime::RuntimeScope::Audit)
            .unwrap()
            .agents
            .into_iter()
            .find(|agent| agent.agent_id == key)
            .unwrap_or_else(|| panic!("row {key}"))
    };
    let failed_metadata = |agent_id: &str| {
        store
            .read_events()
            .unwrap()
            .into_iter()
            .rev()
            .find_map(|event| {
                let crate::store::event::EventKind::AgentLaunch(payload) = event.kind() else {
                    return None;
                };
                (payload.agent_id.as_str() == agent_id && payload.state == AgentLaunchState::Failed)
                    .then_some((payload.worktree_branch, payload.description))
            })
            .unwrap_or_else(|| panic!("missing Failed launch event for {agent_id}"))
    };

    let unbound = store
        .begin_agent_launch_batch(
            &[launch_request("launch_unbound", AgentLaunchName::Mint)],
            scope.clone(),
        )
        .unwrap();
    let unbound_id = unbound.single_identity().unwrap();
    assert!(
        store
            .cancel_unbound_agent_launch(
                &unbound_id.kind,
                &unbound_id.agent_id,
                "session",
                dir.path(),
            )
            .unwrap()
    );
    assert_eq!(failed_metadata("launch_unbound"), (None, None));

    let first = store
        .begin_agent_launch_batch(
            &[launch_request(
                "launch_holder",
                AgentLaunchName::Explicit("coder".into()),
            )],
            scope.clone(),
        )
        .unwrap();
    store
        .bind_agent_launch(
            first.single_identity().unwrap(),
            "session",
            dir.path(),
            &crate::ids::PaneId::parse("tmux:%1").unwrap(),
            None,
        )
        .unwrap();
    let source = audit_row("launch_holder");

    let aborted_swap = store
        .begin_agent_swap(
            &source,
            &launch_request("launch_abort", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap();
    assert_eq!(
        store
            .abort_agent_swap(aborted_swap.single_identity().unwrap(), &scope)
            .unwrap(),
        SwapAbort::Aborted
    );
    assert_eq!(
        failed_metadata("launch_abort"),
        (Some("feat/swap".to_owned()), None)
    );

    let _cancelled_swap = store
        .begin_agent_swap(
            &source,
            &launch_request("launch_cancel_swap", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap();
    assert!(
        store
            .cancel_unbound_swap(&audit_row("launch_cancel_swap"), "session", dir.path())
            .unwrap()
    );
    assert_eq!(failed_metadata("launch_cancel_swap"), (None, None));

    let _abandoned_swap = store
        .begin_agent_swap(
            &source,
            &launch_request("launch_abandoned", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap();
    let later = jiff::Timestamp::now() + SWAP_RESERVATION_OPEN + Duration::from_secs(1);
    store
        .begin_agent_swap_with(
            &source,
            &launch_request("launch_next", AgentLaunchName::Mint),
            scope,
            || later,
        )
        .unwrap();
    assert_eq!(failed_metadata("launch_abandoned"), (None, None));
}

#[test]
fn commit_and_hook_transaction_wake_once_per_event() {
    use std::os::unix::net::UnixDatagram;

    use crate::agents::{AgentLifecycleObservation, LifecycleSignal};
    use crate::wakeup::events::{SidebarEvent, SidebarEventEnvelope};

    let dir = tempfile::Builder::new()
        .prefix("sw")
        .tempdir_in("/tmp")
        .expect("tempdir");
    let workspace_id = WorkspaceId::from_project_root(dir.path());
    let paths = StatePaths::under(workspace_id.clone(), dir.path()).expect("state paths");
    let runtime = RuntimePaths::under(workspace_id.clone(), dir.path()).expect("runtime paths");
    let store = Store::open(paths, runtime).expect("open store");
    std::fs::create_dir_all(&store.runtime_paths().sock_dir).expect("sock_dir");
    let wake_path = store
        .runtime_paths()
        .sidebar_host_wake_socket_path(crate::ids::MuxName::Tmux, "rimz-test");
    let recv = UnixDatagram::bind(&wake_path).expect("bind host wake socket");
    recv.set_nonblocking(true).expect("nonblocking");

    let drain_wakes = || {
        let mut buf = [0u8; 4096];
        let mut wakes = Vec::new();
        loop {
            match recv.recv(&mut buf) {
                Ok(n) => {
                    let envelope: SidebarEventEnvelope =
                        serde_json::from_slice(&buf[..n]).expect("decode wake");
                    wakes.push(envelope.event);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) => panic!("unexpected wake recv error: {err}"),
            }
        }
        wakes
    };

    let msg = MessageRecord::new(
        workspace_id,
        &agent_state("claude", "sess-1", Some("coder")),
        "hello".to_owned(),
        DeliveryGate::Done,
    );
    store
        .record_argv_prompt(&msg, "rimz-test")
        .expect("record argv prompt");
    assert_eq!(
        drain_wakes(),
        vec![
            SidebarEvent::StoreDelta {
                event_method: Some("message.queued".to_owned()),
                agent_signal: None,
            },
            SidebarEvent::StoreDelta {
                event_method: Some("message.sent".to_owned()),
                agent_signal: None,
            },
        ]
    );

    let scoped = store.for_hook_ingress(EventId::new(), jiff::Timestamp::now());
    scoped
        .with_hook_transaction::<_, StoreErr>(|scoped| {
            for signal in [
                LifecycleSignal::Registered,
                LifecycleSignal::TurnStarted { turn_id: None },
            ] {
                scoped.append_agent_lifecycle(AgentLifecycleIntent {
                    session_name: "rimz-test",
                    agent_kind: AgentKind::new_unchecked("claude"),
                    event_name: "fixture",
                    observation: &AgentLifecycleObservation::new(
                        Some(AgentSessionId::from("sess-wake")),
                        signal,
                    ),
                    spawned_subagents: &[],
                })?;
                assert!(
                    drain_wakes().is_empty(),
                    "staged hook transaction must not wake before commit"
                );
            }
            Ok(())
        })
        .expect("hook transaction");
    assert_eq!(
        drain_wakes(),
        vec![
            SidebarEvent::StoreDelta {
                event_method: Some("agent.lifecycle".to_owned()),
                agent_signal: Some(LifecycleSignal::Registered.tag().to_owned()),
            },
            SidebarEvent::StoreDelta {
                event_method: Some("agent.lifecycle".to_owned()),
                agent_signal: Some(
                    LifecycleSignal::TurnStarted { turn_id: None }
                        .tag()
                        .to_owned()
                ),
            },
        ]
    );
}
