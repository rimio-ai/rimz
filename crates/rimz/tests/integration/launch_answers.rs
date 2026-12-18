use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::net::Shutdown;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rimz::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal};
use rimz::launcher::LaunchOutcome;
use rimz::launcher::UnattendedRefusal;
use rimz::launcher::answer_channel::{
    AnswerHost, ChildMessage, LAUNCH_ANSWERS_ENV, LaunchAsk, LaunchReceipt, LaunchRefusal,
    RecvStatus,
};
use rimz::store::event::EventEnvelope;

use crate::agent_launch::team_worktree_launch_env;
use crate::common::git::{commit_file, git, init_repo};
use crate::common::room::{MATERIALIZED_ROOM_PANES, seed_live_zellij_room};
use crate::common::{
    CommandTimeoutExt, Env, canonical, path_with_front, trust_claude_project, write_env_dump_shim,
    write_fake_login_shell,
};

fn add_unmanaged_worktree(env: &Env, name: &str) -> PathBuf {
    let path = env.home_root.join("project-worktrees").join(name);
    let path_arg = path.to_str().expect("utf8 worktree path");
    git(
        &env.project_root,
        &["worktree", "add", "-b", name, path_arg],
    );
    std::fs::write(path.join("README.md"), "unfinished work\n").unwrap();
    std::fs::write(path.join("notes.txt"), "user scratch\n").unwrap();
    trust_claude_project(env, &path);
    path
}

fn assert_unmanaged_untouched(path: &Path) {
    assert!(
        rimz::worktree::read_marker_for_worktree(path)
            .expect("read marker")
            .is_none(),
        "unmanaged worktree must stay unmarked"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("README.md")).unwrap(),
        "unfinished work\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("notes.txt")).unwrap(),
        "user scratch\n"
    );
}

fn palette_launch_command(env: &Env, args: &[&str], zellij_bin: &Path) -> Command {
    let shim = write_env_dump_shim(env, "claude");
    let workspace = env.resolve_workspace(&env.project_root);
    seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(MATERIALIZED_ROOM_PANES).unwrap(),
    );
    let mut cmd = env.rimz();
    cmd.args(["--mux", "zellij"])
        .args(args)
        .current_dir(&env.project_root)
        .envs(rimz::workspace::pin_env(
            &workspace.workspace_id,
            &workspace.project_root,
        ))
        .env_remove("TMUX_PANE")
        .env_remove("ZELLIJ_PANE_ID")
        .env(rimz::launch_history::PALETTE_LAUNCH_ENV, "1")
        .env("SHELL", write_fake_login_shell(env, "rimz-test-sh", &[]))
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("PATH", path_with_front(&shim))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", env.home_root.join("agent-env"))
        .env("RIMZ_ZELLIJ_BIN", zellij_bin)
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"))
        .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_CLIENTS",
            "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_3 claude\n",
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"sh"},{"id":3,"is_plugin":false,"tab_id":2,"title":"claude","pane_command":"claude"}]"#,
        )
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        );
    cmd
}

fn spawn_as_palette(mut cmd: Command) -> (Child, AnswerHost, File) {
    let stderr = tempfile::tempfile().expect("stderr capture file");
    let stderr_child = stderr.try_clone().expect("clone stderr file");
    let pending = AnswerHost::attach(&mut cmd).expect("attach answer host");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_child))
        .process_group(0);
    let child = cmd.spawn().expect("spawn palette launch child");
    let host = pending.after_spawn();
    (child, host, stderr)
}

fn read_stderr(file: &mut File) -> String {
    file.seek(SeekFrom::Start(0)).unwrap();
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    text
}

fn wait_child_exit(child: &mut Child, timeout: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("poll child") {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not exit within {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn wait_host_recv(host: &mut AnswerHost, timeout: Duration) -> RecvStatus {
    let deadline = Instant::now() + timeout;
    loop {
        match host.try_recv() {
            RecvStatus::Pending if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            status => return status,
        }
    }
}

fn assert_child_still_blocked(child: &mut Child) {
    std::thread::sleep(Duration::from_millis(60));
    assert!(
        child.try_wait().expect("poll blocked child").is_none(),
        "child must stay blocked until host replies"
    );
}

#[test]
fn answer_channel_unmanaged_checkout_end_to_end_as_palette_spawns() {
    let env = team_worktree_launch_env();
    let worktree = add_unmanaged_worktree(&env, "review");
    let expected_path = rimz::worktree::worktree_path(
        &canonical(&env.project_root),
        &rimz::config::WorktreeConfig::default(),
        "review",
    )
    .expect("expected worktree path")
    .display()
    .to_string();
    let shim = crate::common::zellij_trace_shim();
    let declined_code = i32::from(LaunchOutcome::DECLINED_EXIT_CODE);

    let (mut child, mut host, mut stderr_file) = spawn_as_palette(palette_launch_command(
        &env,
        &["agents", "launch", "worker", "-w", "review"],
        &shim,
    ));
    let message = wait_host_recv(&mut host, Duration::from_secs(10));
    let stderr_so_far = read_stderr(&mut stderr_file);
    match message {
        RecvStatus::Message(ChildMessage::Ask(LaunchAsk::UnmanagedCheckout {
            text,
            name,
            path,
        })) => {
            assert_eq!(name, "review");
            assert_eq!(path, expected_path);
            assert!(text.contains("not RimZ-managed"), "{text}");
            assert!(text.contains("review"), "{text}");
        }
        other => panic!("expected UnmanagedCheckout ask, got {other:?}; stderr:\n{stderr_so_far}"),
    }
    assert_child_still_blocked(&mut child);
    host.send_answer(false).expect("send decline");
    let status = wait_child_exit(&mut child, Duration::from_secs(10));
    let stderr = read_stderr(&mut stderr_file);
    assert_eq!(status.code(), Some(declined_code), "{stderr}");
    assert!(
        stderr.contains("Launch aborted; nothing changed."),
        "{stderr}"
    );
    assert!(!stderr.contains("error:"), "{stderr}");
    assert!(env.store().snapshot_cached().unwrap().agents.is_empty());
    assert_unmanaged_untouched(&worktree);

    let (mut child, mut host, mut stderr_file) = spawn_as_palette(palette_launch_command(
        &env,
        &["agents", "launch", "worker", "-w", "review"],
        &shim,
    ));
    assert!(matches!(
        wait_host_recv(&mut host, Duration::from_secs(10)),
        RecvStatus::Message(ChildMessage::Ask(LaunchAsk::UnmanagedCheckout { .. }))
    ));
    assert_child_still_blocked(&mut child);
    drop(host);
    let status = wait_child_exit(&mut child, Duration::from_secs(10));
    let stderr = read_stderr(&mut stderr_file);
    assert_eq!(status.code(), Some(declined_code), "{stderr}");
    assert!(env.store().snapshot_cached().unwrap().agents.is_empty());
    assert_unmanaged_untouched(&worktree);

    let (mut child, host, mut stderr_file) = spawn_as_palette(palette_launch_command(
        &env,
        &["agents", "launch", "worker", "-w", "review"],
        &shim,
    ));
    drop(host);
    let status = wait_child_exit(&mut child, Duration::from_secs(10));
    let stderr = read_stderr(&mut stderr_file);
    assert_eq!(status.code(), Some(declined_code), "{stderr}");
    assert!(env.store().snapshot_cached().unwrap().agents.is_empty());
    assert_unmanaged_untouched(&worktree);

    for raw_reply in [None, Some("garbage-not-json\n")] {
        let (host_raw, child_raw) = UnixStream::pair().expect("raw socketpair");
        rustix::io::fcntl_setfd(&child_raw, rustix::io::FdFlags::empty()).expect("clear cloexec");
        let mut stderr_file = tempfile::tempfile().expect("stderr capture");
        let stderr_child = stderr_file.try_clone().unwrap();
        let mut cmd =
            palette_launch_command(&env, &["agents", "launch", "worker", "-w", "review"], &shim);
        cmd.env(LAUNCH_ANSWERS_ENV, child_raw.as_raw_fd().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_child))
            .process_group(0);
        let mut child = cmd.spawn().expect("spawn raw-channel child");
        drop(child_raw);

        host_raw
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(host_raw.try_clone().unwrap());
        let mut line = String::new();
        let bytes = reader.read_line(&mut line).expect("read raw JSON line");
        assert!(bytes > 0 && line.ends_with('\n'), "{line:?}");
        let decoded: ChildMessage = serde_json::from_str(line.trim()).expect("valid JSON line");
        assert!(matches!(
            decoded,
            ChildMessage::Ask(LaunchAsk::UnmanagedCheckout { ref name, .. }) if name == "review"
        ));
        assert_child_still_blocked(&mut child);
        match raw_reply {
            Some(garbage) => {
                let mut writer = host_raw;
                writer.write_all(garbage.as_bytes()).unwrap();
                writer.flush().unwrap();
            }
            None => {
                host_raw.shutdown(Shutdown::Write).unwrap();
            }
        }
        let status = wait_child_exit(&mut child, Duration::from_secs(10));
        let stderr = read_stderr(&mut stderr_file);
        assert_eq!(status.code(), Some(declined_code), "{stderr}");
        assert!(env.store().snapshot_cached().unwrap().agents.is_empty());
        assert_unmanaged_untouched(&worktree);
    }

    let (mut child, mut host, mut stderr_file) = spawn_as_palette(palette_launch_command(
        &env,
        &["agents", "launch", "worker", "-w", "review"],
        &shim,
    ));
    assert!(matches!(
        wait_host_recv(&mut host, Duration::from_secs(10)),
        RecvStatus::Message(ChildMessage::Ask(LaunchAsk::UnmanagedCheckout { .. }))
    ));
    assert_child_still_blocked(&mut child);
    host.send_answer(true).expect("send accept");
    let status = wait_child_exit(&mut child, Duration::from_secs(10));
    let stderr = read_stderr(&mut stderr_file);
    assert!(status.success(), "{stderr}");
    let receipt = wait_host_recv(&mut host, Duration::from_secs(5));
    let agent_id = match receipt {
        RecvStatus::Message(ChildMessage::Receipt(LaunchReceipt::StartedFresh {
            agent_id: Some(agent_id),
        })) => agent_id,
        other => panic!("expected StartedFresh launch receipt, got {other:?}; stderr:\n{stderr}"),
    };
    assert_eq!(
        wait_host_recv(&mut host, Duration::from_secs(5)),
        RecvStatus::Closed
    );
    let snapshot = env.store().snapshot_cached().unwrap();
    assert!(
        snapshot
            .agents
            .iter()
            .any(|agent| agent.agent_id.as_str() == agent_id),
        "receipt agent_id {agent_id:?} missing from snapshot agents: {:?}",
        snapshot.agents
    );
    assert_unmanaged_untouched(&worktree);
}

#[test]
fn answer_channel_cross_repo_ask_carries_both_roots_without_root_advice() {
    let env = team_worktree_launch_env();
    let other_repo = env.home_root.join("other-repo");
    std::fs::create_dir_all(&other_repo).unwrap();
    init_repo(&other_repo);
    let room_root = canonical(&env.project_root);
    let git_root = canonical(&other_repo);
    let cross_tree = env.home_root.join("other-repo-worktrees/cross-demo");
    trust_claude_project(&env, &cross_tree);
    let shim = crate::common::zellij_trace_shim();

    let mut cmd = palette_launch_command(
        &env,
        &["agents", "launch", "worker", "-w", "cross-demo"],
        &shim,
    );
    cmd.current_dir(&other_repo);
    let (mut child, mut host, mut stderr_file) = spawn_as_palette(cmd);
    let message = wait_host_recv(&mut host, Duration::from_secs(10));
    let stderr_so_far = read_stderr(&mut stderr_file);
    match message {
        RecvStatus::Message(ChildMessage::Ask(LaunchAsk::CrossRepo {
            text,
            room_root: got_room,
            git_root: got_git,
        })) => {
            assert_eq!(got_room, room_root.display().to_string());
            assert_eq!(got_git, git_root.display().to_string());
            assert!(text.contains("room root: ~/project\n"), "{text}");
            assert!(text.contains("current git root: ~/other-repo\n"), "{text}");
            assert!(!text.contains("--root"), "{text}");
        }
        other => panic!("expected CrossRepo ask, got {other:?}; stderr:\n{stderr_so_far}"),
    }
    assert_child_still_blocked(&mut child);
    host.send_answer(false).expect("decline cross-repo");
    let status = wait_child_exit(&mut child, Duration::from_secs(10));
    let stderr = read_stderr(&mut stderr_file);
    assert_eq!(
        status.code(),
        Some(i32::from(LaunchOutcome::DECLINED_EXIT_CODE)),
        "{stderr}"
    );
    assert!(
        stderr.contains("Launch aborted; nothing changed."),
        "{stderr}"
    );
    assert!(!stderr.contains("error:"), "{stderr}");
    assert!(!cross_tree.exists());

    let mut cmd = palette_launch_command(
        &env,
        &["agents", "launch", "worker", "-w", "cross-demo"],
        &shim,
    );
    cmd.current_dir(&other_repo);
    let (mut child, mut host, mut stderr_file) = spawn_as_palette(cmd);
    assert!(matches!(
        wait_host_recv(&mut host, Duration::from_secs(10)),
        RecvStatus::Message(ChildMessage::Ask(LaunchAsk::CrossRepo { .. }))
    ));
    host.send_answer(true).expect("accept cross-repo");
    let status = wait_child_exit(&mut child, Duration::from_secs(10));
    let stderr = read_stderr(&mut stderr_file);
    assert!(status.success(), "{stderr}");
    assert!(cross_tree.is_dir());
}

#[test]
fn answer_channel_security_agent_caller_refuses_with_exit_3() {
    let env = team_worktree_launch_env();
    let worktree = add_unmanaged_worktree(&env, "review");
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &rimz::ids::AgentKind::new_unchecked("claude"),
            rimz::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "agent-caller-1".into(),
                launch_id: Some("agent-caller-1".into()),
                agent_name: "caller".into(),
                agent_name_explicit: true,
                launch: LaunchParams::default(),
                state: rimz::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(rimz::ids::PaneId::from_parts(
                    rimz::ids::MuxName::Zellij,
                    "terminal_3",
                )),
                runtime_owner: Some(rimz::store::runtime::current_process_owner(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    "agent-caller-1",
                )),
                worktree_path: Some(canonical(&env.project_root).display().to_string()),
                worktree_branch: Some("main".to_owned()),
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    let shim = crate::common::zellij_trace_shim();

    let mut cmd =
        palette_launch_command(&env, &["agents", "launch", "worker", "-w", "review"], &shim);
    cmd.env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
        .env(rimz::harness::launch::ENV_AGENT_ID, "agent-caller-1");
    let (mut child, mut host, mut stderr_file) = spawn_as_palette(cmd);

    let host_thread = std::thread::spawn(move || {
        let mut saw_message = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match host.try_recv() {
                RecvStatus::Message(_) => {
                    saw_message = true;
                    let _ = host.send_answer(true);
                }
                RecvStatus::Closed => break,
                RecvStatus::Pending if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                RecvStatus::Pending => break,
            }
        }
        saw_message
    });

    let status = wait_child_exit(&mut child, Duration::from_secs(10));
    let stderr = read_stderr(&mut stderr_file);
    let saw_message = host_thread.join().expect("join host thread");

    assert_eq!(
        status.code(),
        Some(i32::from(UnattendedRefusal::EXIT_CODE)),
        "{stderr}"
    );
    assert!(
        !saw_message,
        "agent caller must never write to answer channel"
    );
    assert!(stderr.contains("rerun in a terminal"), "{stderr}");
    assert_eq!(env.store().snapshot_cached().unwrap().agents.len(), 1);
    assert_unmanaged_untouched(&worktree);
}

#[test]
fn answer_channel_security_unusable_fd_falls_back_to_exit_3() {
    let env = team_worktree_launch_env();
    let worktree = add_unmanaged_worktree(&env, "review");
    let shim = crate::common::zellij_trace_shim();

    for raw in ["nope", "", "-1", "0", "1", "2", "999999"] {
        let mut cmd =
            palette_launch_command(&env, &["agents", "launch", "worker", "-w", "review"], &shim);
        cmd.env(LAUNCH_ANSWERS_ENV, raw).stdin(Stdio::null());
        let output = cmd.bounded_output().expect("run with invalid env");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(i32::from(UnattendedRefusal::EXIT_CODE)),
            "raw={raw:?} stderr:\n{stderr}"
        );
        assert!(stderr.contains("rerun in a terminal"), "{stderr}");
    }

    let (pipe_r, pipe_w) = nix::unistd::pipe().expect("pipe");
    rustix::io::fcntl_setfd(&pipe_r, rustix::io::FdFlags::empty()).expect("clear pipe cloexec");
    let mut cmd =
        palette_launch_command(&env, &["agents", "launch", "worker", "-w", "review"], &shim);
    cmd.env(LAUNCH_ANSWERS_ENV, pipe_r.as_raw_fd().to_string())
        .stdin(Stdio::null());
    let output = cmd.bounded_output().expect("run with pipe fd");
    drop((pipe_r, pipe_w));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(i32::from(UnattendedRefusal::EXIT_CODE)),
        "pipe fd stderr:\n{stderr}"
    );
    assert!(stderr.contains("rerun in a terminal"), "{stderr}");

    let file = tempfile::tempfile().expect("tempfile");
    rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty()).expect("clear file cloexec");
    let mut cmd =
        palette_launch_command(&env, &["agents", "launch", "worker", "-w", "review"], &shim);
    cmd.env(LAUNCH_ANSWERS_ENV, file.as_raw_fd().to_string())
        .stdin(Stdio::null());
    let output = cmd.bounded_output().expect("run with file fd");
    drop(file);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(i32::from(UnattendedRefusal::EXIT_CODE)),
        "file fd stderr:\n{stderr}"
    );
    assert!(stderr.contains("rerun in a terminal"), "{stderr}");

    assert!(env.store().snapshot_cached().unwrap().agents.is_empty());
    assert_unmanaged_untouched(&worktree);
}

#[test]
fn unmanaged_checkout_without_answer_channel_keeps_exit_3() {
    let env = team_worktree_launch_env();
    let worktree = add_unmanaged_worktree(&env, "review");
    let shim = crate::common::zellij_trace_shim();

    let mut cmd =
        palette_launch_command(&env, &["agents", "launch", "worker", "-w", "review"], &shim);
    cmd.env_remove(LAUNCH_ANSWERS_ENV).stdin(Stdio::null());
    let output = cmd.bounded_output().expect("run without channel");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(i32::from(UnattendedRefusal::EXIT_CODE)),
        "{stderr}"
    );
    assert!(stderr.contains("rerun in a terminal"), "{stderr}");
    assert!(env.store().snapshot_cached().unwrap().agents.is_empty());
    assert_unmanaged_untouched(&worktree);
}

#[test]
fn declined_exits_4_across_all_cli_launch_front_doors() {
    let env = team_worktree_launch_env();
    let worktree = add_unmanaged_worktree(&env, "review");
    let shim = crate::common::zellij_trace_shim();
    let declined_code = i32::from(LaunchOutcome::DECLINED_EXIT_CODE);

    let doors: &[(&str, &[&str])] = &[
        (
            "agents launch",
            &["agents", "launch", "worker", "-w", "review"],
        ),
        ("agents spec", &["agents", "worker", "-w", "review"]),
        ("teams launch", &["teams", "launch", "solo#review"]),
        ("teams team", &["teams", "solo#review"]),
        (
            "message --create",
            &[
                "message",
                "@claude",
                "--worktree",
                "review",
                "--create",
                "hello",
            ],
        ),
        (
            "agents -p",
            &["agents", "worker", "-p", "hello", "-w", "review"],
        ),
        (
            "agents --stay false",
            &[
                "agents", "worker", "hello", "--stay", "false", "-w", "review",
            ],
        ),
    ];

    for (label, args) in doors {
        let (mut child, mut host, mut stderr_file) =
            spawn_as_palette(palette_launch_command(&env, args, &shim));
        let msg = wait_host_recv(&mut host, Duration::from_secs(10));
        let stderr_so_far = read_stderr(&mut stderr_file);
        assert!(
            matches!(
                msg,
                RecvStatus::Message(ChildMessage::Ask(LaunchAsk::UnmanagedCheckout { .. }))
            ),
            "{label}: expected UnmanagedCheckout ask, got {msg:?}; stderr:\n{stderr_so_far}"
        );
        host.send_answer(false).expect("send decline");
        let status = wait_child_exit(&mut child, Duration::from_secs(10));
        let stderr = read_stderr(&mut stderr_file);
        assert_eq!(
            status.code(),
            Some(declined_code),
            "{label}: expected exit {declined_code}; stderr:\n{stderr}"
        );
        assert!(
            stderr.contains("Launch aborted; nothing changed."),
            "{label}: missing abort line; stderr:\n{stderr}"
        );
        assert!(
            !stderr.contains("error:") && !stderr.contains("rimz: launch declined"),
            "{label}: unexpected extra stderr:\n{stderr}"
        );
    }

    assert!(env.store().snapshot_cached().unwrap().agents.is_empty());
    assert_unmanaged_untouched(&worktree);

    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &rimz::ids::AgentKind::new_unchecked("claude"),
            rimz::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: "live-worker-1".into(),
                launch_id: Some("live-worker-1".into()),
                agent_name: "worker-live".into(),
                agent_name_explicit: false,
                launch: LaunchParams {
                    profile: Some("worker".to_owned()),
                    team: Some("solo".to_owned()),
                    role: Some("lead".to_owned()),
                    lane: Some(rimz::worktree::own_lane(&env.project_root, &worktree)),
                    ..LaunchParams::default()
                },
                state: rimz::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(rimz::ids::PaneId::from_parts(
                    rimz::ids::MuxName::Zellij,
                    "terminal_3",
                )),
                runtime_owner: Some(rimz::store::runtime::current_process_owner(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    "live-worker-1",
                )),
                worktree_path: Some(canonical(&worktree).display().to_string()),
                worktree_branch: Some("review".to_owned()),
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    let mut existing_cmd = palette_launch_command(&env, &["teams", "solo#review"], &shim);
    seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(
            r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":3,"is_plugin":false,"tab_id":2,"title":"claude","pane_command":"claude"}]"#,
        )
        .unwrap(),
    );
    let existing = existing_cmd
        .stdin(Stdio::null())
        .bounded_output()
        .expect("relaunch existing cohort");
    let stderr = String::from_utf8_lossy(&existing.stderr);
    assert!(existing.status.success(), "{stderr}");
    assert!(
        stderr.contains("solo#review is already running"),
        "{stderr}"
    );
}

struct PidGuard {
    pid_file: PathBuf,
}

impl Drop for PidGuard {
    fn drop(&mut self) {
        if let Ok(raw) = std::fs::read_to_string(&self.pid_file)
            && let Ok(pid) = raw.trim().parse::<i32>()
        {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}

#[test]
fn adopted_fd_is_cloexec_before_child_spawns_subprocesses() {
    let env = team_worktree_launch_env();
    let _worktree = add_unmanaged_worktree(&env, "review");
    let real_shim = crate::common::zellij_trace_shim();
    let pid_file = env.home_root.join("grandchild.pid");
    let _guard = PidGuard {
        pid_file: pid_file.clone(),
    };
    let wrapper = env.home_root.join("zellij-grandchild.sh");
    let script = format!(
        "#!/bin/sh\nif [ ! -f '{pid}' ]; then\n  sleep 30 </dev/null >/dev/null 2>&1 &\n  echo $! > '{pid}'\nfi\nexec '{shim}' \"$@\"\n",
        pid = pid_file.display(),
        shim = real_shim.display(),
    );
    std::fs::write(&wrapper, script).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (mut child, mut host, mut stderr_file) = spawn_as_palette(palette_launch_command(
        &env,
        &["agents", "launch", "worker", "-w", "review"],
        &wrapper,
    ));
    assert!(matches!(
        wait_host_recv(&mut host, Duration::from_secs(10)),
        RecvStatus::Message(ChildMessage::Ask(LaunchAsk::UnmanagedCheckout { .. }))
    ));
    host.send_answer(true).expect("accept");
    let status = wait_child_exit(&mut child, Duration::from_secs(10));
    let stderr = read_stderr(&mut stderr_file);
    assert!(status.success(), "{stderr}");

    let raw_pid = std::fs::read_to_string(&pid_file).expect("grandchild pid written");
    let pid: i32 = raw_pid.trim().parse().expect("numeric grandchild pid");
    let receipt = wait_host_recv(&mut host, Duration::from_secs(2));
    let agent_id = match receipt {
        RecvStatus::Message(ChildMessage::Receipt(LaunchReceipt::StartedFresh {
            agent_id: Some(agent_id),
        })) => agent_id,
        other => panic!("expected StartedFresh launch receipt, got {other:?}; stderr:\n{stderr}"),
    };
    let snapshot = env.store().snapshot_cached().unwrap();
    assert!(
        snapshot
            .agents
            .iter()
            .any(|agent| agent.agent_id.as_str() == agent_id),
        "receipt agent_id {agent_id:?} missing from snapshot agents: {:?}",
        snapshot.agents
    );
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok(),
        "grandchild must still be alive when checking CLOEXEC"
    );
    assert_eq!(
        wait_host_recv(&mut host, Duration::from_secs(2)),
        RecvStatus::Closed,
        "grandchild inherited the answer channel fd instead of CLOEXEC closing it"
    );
}

#[test]
fn wip_refusal_reaches_host_before_exit_1_for_existing_only_and_cohort_paths() {
    let env = team_worktree_launch_env();
    let output = env
        .rimz()
        .args(["worktree", "new", "demo"])
        .bounded_output()
        .expect("create managed worktree");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let tree = env.home_root.join("project-worktrees/demo");
    trust_claude_project(&env, &tree);
    commit_file(&tree, "wip.txt", "work in progress\n", "wip");
    let shim = crate::common::zellij_trace_shim();

    let (mut child, mut host, mut stderr_file) = spawn_as_palette(palette_launch_command(
        &env,
        &["agents", "launch", "worker", "-w", "demo"],
        &shim,
    ));
    let message = wait_host_recv(&mut host, Duration::from_secs(10));
    let status = wait_child_exit(&mut child, Duration::from_secs(10));
    let stderr = read_stderr(&mut stderr_file);
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "worktree `demo` has work in progress; launch fresh with `rimz agents worker -w demo --existing`"
        ),
        "{stderr}"
    );
    match message {
        RecvStatus::Message(ChildMessage::Refused(LaunchRefusal::WorkInProgress {
            name,
            facts,
            existing,
            resume,
        })) => {
            assert_eq!(name, "demo");
            assert_eq!(facts.len(), 3, "{facts:?}");
            assert_eq!(
                existing,
                vec!["rimz", "agents", "worker", "-w", "demo", "--existing"]
            );
            assert_eq!(resume, None);
        }
        other => {
            panic!("expected ExistingOnly WorkInProgress refusal, got {other:?}; stderr:\n{stderr}")
        }
    }
    assert_eq!(
        wait_host_recv(&mut host, Duration::from_secs(2)),
        RecvStatus::Closed
    );

    let (mut child, mut host, mut stderr_file) = spawn_as_palette(palette_launch_command(
        &env,
        &["agents", "worker", "-p", "check", "-w", "demo"],
        &shim,
    ));
    let message = wait_host_recv(&mut host, Duration::from_secs(10));
    let status = wait_child_exit(&mut child, Duration::from_secs(10));
    let stderr = read_stderr(&mut stderr_file);
    assert_eq!(status.code(), Some(2), "{stderr}");
    match message {
        RecvStatus::Message(ChildMessage::Refused(LaunchRefusal::WorkInProgress {
            name,
            facts,
            existing,
            resume,
        })) => {
            assert_eq!(name, "demo");
            assert_eq!(facts.len(), 3, "{facts:?}");
            assert_eq!(
                existing,
                vec![
                    "rimz",
                    "agents",
                    "worker",
                    "-p",
                    "-w",
                    "demo",
                    "--existing",
                    "check",
                ]
            );
            assert_eq!(resume, None);
        }
        other => panic!(
            "expected supervised ExistingOnly WorkInProgress refusal, got {other:?}; stderr:\n{stderr}"
        ),
    }

    let workspace = env.resolve_workspace(&env.project_root);
    for (signal, source) in [
        (LifecycleSignal::Registered, "test"),
        (LifecycleSignal::Ended, "rimz.agent-ended"),
    ] {
        let mut observation = AgentLifecycleObservation::new(Some("closed-solo-1".into()), signal);
        observation.worktree_path = Some(tree.display().to_string());
        observation.launch = LaunchParams {
            profile: Some("worker".to_owned()),
            team: Some("solo".to_owned()),
            role: Some("lead".to_owned()),
            lane: Some(rimz::worktree::own_lane(&env.project_root, &tree)),
            ..LaunchParams::default()
        };
        env.store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                source,
                &observation,
            ))
            .unwrap();
    }

    let (mut child, mut host, mut stderr_file) =
        spawn_as_palette(palette_launch_command(&env, &["teams", "solo#demo"], &shim));
    let message = wait_host_recv(&mut host, Duration::from_secs(10));
    let status = wait_child_exit(&mut child, Duration::from_secs(10));
    let stderr = read_stderr(&mut stderr_file);
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "worktree `demo` has work in progress; resume with `rimz teams resume 'solo#demo'`, or launch fresh with `rimz teams 'solo#demo' --existing`"
        ),
        "{stderr}"
    );
    match message {
        RecvStatus::Message(ChildMessage::Refused(LaunchRefusal::WorkInProgress {
            name,
            facts,
            existing,
            resume,
        })) => {
            assert_eq!(name, "demo");
            assert_eq!(facts.len(), 3, "{facts:?}");
            assert_eq!(existing, vec!["rimz", "teams", "solo#demo", "--existing"]);
            assert_eq!(
                resume,
                Some(vec![
                    "rimz".to_owned(),
                    "teams".to_owned(),
                    "resume".to_owned(),
                    "solo#demo".to_owned(),
                ])
            );
        }
        other => panic!("expected Cohort WorkInProgress refusal, got {other:?}; stderr:\n{stderr}"),
    }
    assert_eq!(
        wait_host_recv(&mut host, Duration::from_secs(2)),
        RecvStatus::Closed
    );
}

#[test]
fn new_pane_launch_splits_only_after_the_host_clears_the_way() {
    let env = team_worktree_launch_env();
    let shim = crate::common::zellij_trace_shim();
    let log = env.home_root.join("mux.log");
    let opener = rimz::ids::PaneId::parse("zellij:terminal_3").unwrap();
    let new_pane_lines = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("action\tnew-pane"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };

    for (proceed, split_fails) in [(false, false), (true, false), (true, true)] {
        let _ = std::fs::remove_file(&log);
        let mut cmd =
            palette_launch_command(&env, &["agents", "launch", "worker", "--new-pane"], &shim);
        cmd.env("ZELLIJ_PANE_ID", "3");
        if split_fails {
            cmd.env("RIMZ_TEST_ZELLIJ_FAIL_NEW_PANE", "1");
        }
        let (mut child, mut host, mut stderr_file) = spawn_as_palette(cmd);
        let message = wait_host_recv(&mut host, Duration::from_secs(10));
        let stderr_so_far = read_stderr(&mut stderr_file);
        assert_eq!(
            message,
            RecvStatus::Message(ChildMessage::Placing {
                pane: opener.clone()
            }),
            "{stderr_so_far}"
        );
        assert_child_still_blocked(&mut child);
        assert!(new_pane_lines().is_empty(), "{:?}", new_pane_lines());
        host.send_answer(proceed).expect("send placing reply");
        let status = wait_child_exit(&mut child, Duration::from_secs(10));
        let stderr = read_stderr(&mut stderr_file);
        if split_fails {
            assert!(!status.success(), "{stderr}");
            let lines: Vec<&str> = stderr.lines().collect();
            let at = lines
                .iter()
                .position(|line| *line == "error: splitting the agent into a new pane")
                .unwrap_or_else(|| panic!("{stderr}"));
            assert_eq!(
                lines.get(at + 1),
                Some(&"  simulated zellij new-pane failure"),
                "{stderr}"
            );
            assert!(
                lines.get(at + 2).is_some_and(|line| {
                    line.starts_with("  multiplexer command failed: ")
                        && line.ends_with(": simulated zellij new-pane failure")
                }),
                "{stderr}"
            );
        } else if proceed {
            assert!(status.success(), "{stderr}");
            let splits = new_pane_lines();
            assert_eq!(splits.len(), 1, "{splits:?}");
            assert!(splits[0].contains("\t--no-focus"), "{splits:?}");
        } else {
            assert!(!status.success(), "{stderr}");
            assert!(
                stderr.contains("splitting the agent into a new pane"),
                "{stderr}"
            );
            assert!(stderr.contains("did not clear the way"), "{stderr}");
            assert!(new_pane_lines().is_empty(), "{:?}", new_pane_lines());
        }
    }
}
