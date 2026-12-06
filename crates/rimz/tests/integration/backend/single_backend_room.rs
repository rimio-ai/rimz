//! Live regression tests for the one-root/one-room invariant.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::common::{CommandTimeoutExt, Env, ScrubSessionEnvExt};

#[test]
fn attach_inside_tmux_prints_with_a_notice() {
    let Some(room) = TmuxRoom::start() else {
        return;
    };
    let output = room
        .rimz()
        .args(["--mux", "tmux", "attach", &room.session_name])
        .env("TMUX", "inside")
        .bounded_output()
        .expect("nested attach");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&output.stdout).lines().count(), 1);
    let notice = "rimz: already inside tmux: the room is open but not entered; printed the attach command instead (same as --print). Detach from tmux, then run it again.";
    assert_eq!(
        stderr.lines().filter(|line| *line == notice).count(),
        1,
        "{stderr}"
    );
}

#[test]
fn no_resume_reports_an_unchanged_running_room() {
    let Some(room) = TmuxRoom::start() else {
        return;
    };
    let output = room
        .rimz()
        .args([
            "--mux",
            "tmux",
            "attach",
            &room.session_name,
            "--no-resume",
            "--print",
        ])
        .bounded_output()
        .expect("attach");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stderr.lines().filter(|line| *line == "rimz: --no-resume changed nothing: the room was already running with no parked agents").count(), 1, "{stderr}");
}

#[test]
fn room_name_tracks_state_dir_without_rebirthing_a_live_old_name() {
    let Some(room) = TmuxRoom::start() else {
        return;
    };
    room.close_sidebars();
    let paths = room.env.state_path_for(&room.env.project_root);
    let dir_name = paths.dir_name.as_str();
    assert_eq!(room.tmux_sessions(), vec![dir_name]);
    let mut record = rimz::workspace::record::read(&paths.workspace_record).unwrap();
    assert_eq!(record.session_name, dir_name);
    let owner = (
        record.rimz_bin.clone(),
        record.rimz_build.clone(),
        record.pins.clone(),
    );
    let old = "rimz-old-123456";
    assert!(
        tmux_output(
            &room.env.runtime_root,
            &["rename-session", "-t", dir_name, old]
        )
        .status
        .success()
    );
    record.session_name = old.to_owned();
    rimz::workspace::record::write(&paths, &record).unwrap();
    let session_id = tmux_output(
        &room.env.runtime_root,
        &["display-message", "-p", "-t", old, "#{session_id}"],
    )
    .stdout;

    let list = room
        .rimz()
        .args(["list", "--json"])
        .bounded_output()
        .unwrap();
    assert!(list.status.success());
    let rows: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(rows[0]["session_name"], old);
    assert_eq!(rows[0]["running_on"], "tmux");
    let agents = room
        .rimz()
        .args(["agents", "list"])
        .envs(rimz::workspace::pin_env(
            &record.workspace_id,
            &record.project_root,
        ))
        .bounded_output()
        .unwrap();
    assert!(
        agents.status.success(),
        "{}",
        String::from_utf8_lossy(&agents.stderr)
    );
    for args in [vec!["start"], vec!["attach", "--print"]] {
        let output = room.rimz().args(args).bounded_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains(old));
        assert_eq!(room.tmux_sessions(), vec![old]);
        assert_eq!(
            tmux_output(
                &room.env.runtime_root,
                &["display-message", "-p", "-t", old, "#{session_id}"]
            )
            .stdout,
            session_id
        );
    }
    let preserved = rimz::workspace::record::read(&paths.workspace_record).unwrap();
    assert_eq!(
        (preserved.rimz_bin, preserved.rimz_build, preserved.pins),
        owner
    );
    let reset = room
        .rimz()
        .args(["--mux", "tmux", "reset", "--yes"])
        .bounded_output()
        .unwrap();
    assert!(
        reset.status.success(),
        "{}",
        String::from_utf8_lossy(&reset.stderr)
    );
    assert_eq!(room.tmux_sessions(), vec![dir_name]);
    assert_eq!(
        rimz::workspace::record::read(&paths.workspace_record)
            .unwrap()
            .session_name,
        dir_name
    );
    assert_eq!(
        String::from_utf8(
            tmux_output(
                &room.env.runtime_root,
                &["display-message", "-p", "-t", dir_name, "#S"]
            )
            .stdout
        )
        .unwrap()
        .trim(),
        dir_name
    );
    for args in [vec!["list"], vec!["gc", "--dry-run"]] {
        let output = room.rimz().args(args).bounded_output().unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains(dir_name));
    }
}

#[test]
fn start_refuses_when_rival_backend_runs_room() {
    if which::which("zellij").is_err() {
        crate::common::skip("zellij not on PATH");
        return;
    }
    let Some(room) = TmuxRoom::start() else {
        return;
    };

    seed_recovery_agent(&room, true);
    let paths = room.env.state_path_for(&room.env.project_root);
    let record_before = std::fs::read(&paths.workspace_record).unwrap();
    let mut command = room.rimz();
    pin_zellij_shared_env(&room.env, &mut command);
    let started = Instant::now();
    let output = command
        .args(["--mux", "zellij", "start"])
        .bounded_output()
        .expect("run rival zellij start");

    assert!(
        !output.status.success(),
        "rival zellij start should fail: {:?}",
        output.status,
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "refusal must not wait for the live agent to exit: {stderr}"
    );
    assert!(
        !stderr.contains("previous session ended") && !stderr.contains("Recover "),
        "a live room must not offer recovery: {stderr}"
    );
    assert!(
        stderr.contains(&room.session_name),
        "stderr should name the session, got: {stderr}",
    );
    assert!(
        stderr.contains(
            "already held by another running room (another multiplexer, or a renamed session)"
        ) && stderr.contains("rimz attach")
            && stderr.contains("rimz reset --no-start"),
        "stderr should explain the held room and fixes, got: {stderr}",
    );
    assert!(
        room.tmux_sessions().contains(&room.session_name),
        "refusal must leave the tmux room live",
    );
    assert_eq!(
        std::fs::read(&paths.workspace_record).unwrap(),
        record_before
    );
    let mut zellij = Command::new("zellij");
    pin_zellij_shared_env(&room.env, &mut zellij);
    let listed = zellij
        .args(["list-sessions", "--no-formatting"])
        .bounded_output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&listed.stdout);
    let stderr = String::from_utf8_lossy(&listed.stderr);
    assert!(
        listed.status.success()
            || stdout.contains("No active zellij sessions found")
            || stderr.contains("No active zellij sessions found"),
        "zellij absence must be observed, not a failed query: {stderr}"
    );
    assert!(
        !stdout
            .lines()
            .filter_map(live_zellij_session_name)
            .any(|name| name == room.session_name),
        "refusal must not birth a zellij session"
    );
}

#[test]
fn start_refuses_a_held_old_layout_room_on_the_rival_backend() {
    if which::which("zellij").is_err() {
        crate::common::skip("zellij not on PATH");
        return;
    }
    let Some(room) = TmuxRoom::start() else {
        return;
    };
    let paths = room.env.state_path_for(&room.env.project_root);
    let runtime = room.env.runtime_paths();
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&paths.workspace_record).unwrap()).unwrap();
    record["layout"] = serde_json::json!(1);
    let record = serde_json::to_vec(&record).unwrap();
    std::fs::write(&paths.workspace_record, &record).unwrap();

    let mut command = room.rimz();
    pin_zellij_shared_env(&room.env, &mut command);
    let started = Instant::now();
    let output = command
        .args(["--mux", "zellij", "start"])
        .bounded_output()
        .expect("run rival zellij start");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "held room must refuse: {stderr}");
    assert!(started.elapsed() < Duration::from_secs(4), "{stderr}");
    assert!(
        stderr.contains(
            "already held by another running room (another multiplexer, or a renamed session)"
        ) && stderr.contains(&room.session_name),
        "{stderr}"
    );
    assert!(!stderr.contains("older RimZ"), "{stderr}");
    assert!(room.tmux_sessions().contains(&room.session_name));
    assert!(
        rimz::disk::lock::RoomLock::claim(&runtime.room_lock(), Duration::ZERO)
            .unwrap()
            .is_none(),
        "the live supervisors must still hold the room"
    );
    assert!(paths.root.exists());
    assert!(runtime.root.exists());
    assert_eq!(std::fs::read(&paths.workspace_record).unwrap(), record);
    let mut zellij = Command::new("zellij");
    pin_zellij_shared_env(&room.env, &mut zellij);
    let listed = zellij
        .args(["list-sessions", "--no-formatting"])
        .bounded_output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&listed.stdout);
    let stderr = String::from_utf8_lossy(&listed.stderr);
    assert!(
        listed.status.success()
            || stdout.contains("No active zellij sessions found")
            || stderr.contains("No active zellij sessions found"),
        "zellij absence must be observed, not a failed query: {stderr}"
    );
    assert!(
        !stdout
            .lines()
            .filter_map(live_zellij_session_name)
            .any(|name| name == room.session_name),
        "refusal must not birth a zellij session"
    );
}

#[test]
fn start_refuses_when_room_runs_under_another_session_name() {
    let Some(room) = TmuxRoom::start() else {
        return;
    };
    seed_recovery_agent(&room, false);
    let paths = room.env.state_path_for(&room.env.project_root);
    let record_before = std::fs::read(&paths.workspace_record).unwrap();
    let renamed = "rimz-renamed";
    assert!(
        tmux_output(
            &room.env.runtime_root,
            &["rename-session", "-t", &room.session_name, renamed]
        )
        .status
        .success()
    );

    let bin = room.env.home_root.join("qoder-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let stub = bin.join("qodercli");
    let log = room.env.home_root.join("qoder-probes");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\necho probe >> '{}'\necho 'qodercli 1.1.72'\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(
        &stub,
        <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
    )
    .unwrap();
    let search_path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let started = Instant::now();
    let output = room
        .rimz()
        .args(["--tmux", "start"])
        .env("PATH", search_path)
        .bounded_output()
        .unwrap();
    assert!(
        !output.status.success(),
        "an unrecorded rename must not admit another room"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !log.exists(),
        "refusal must precede provider version probes: {stderr}"
    );
    assert!(
        !stderr.contains("RimZ found"),
        "refusal must precede hook detection notices: {stderr}"
    );
    assert!(
        !stderr.contains("previous session ended") && !stderr.contains("Recover "),
        "a live room must not offer recovery: {stderr}"
    );
    assert!(started.elapsed() < Duration::from_secs(4), "{stderr}");
    assert!(
        stderr.contains(&room.session_name)
            && stderr.contains(
                "already held by another running room (another multiplexer, or a renamed session)"
            )
            && stderr.contains("rimz attach"),
        "stderr: {stderr}"
    );
    assert_eq!(room.tmux_sessions(), vec![renamed]);
    assert_eq!(
        std::fs::read(&paths.workspace_record).unwrap(),
        record_before
    );
}

#[test]
fn attach_refuses_an_unheld_room_once_a_second_room_holds() {
    if which::which("zellij").is_err() {
        crate::common::skip("zellij not on PATH");
        return;
    }
    let Some(room) = TmuxRoom::start() else {
        return;
    };
    room.close_sidebars();
    let runtime = room.env.runtime_paths();
    let released = rimz::disk::lock::RoomLock::claim(&runtime.room_lock(), Duration::from_secs(10))
        .unwrap()
        .expect("closed sidebars release the room");
    drop(released);

    let mut zellij = room.rimz();
    pin_zellij_shared_env(&room.env, &mut zellij);
    let started = zellij
        .args(["--mux", "zellij", "start", "--no-attach"])
        .bounded_output()
        .unwrap();
    assert!(
        started.status.success(),
        "unheld room admits a second room: {}",
        String::from_utf8_lossy(&started.stderr)
    );
    let paths = room.env.state_path_for(&room.env.project_root);
    let record_before = std::fs::read(&paths.workspace_record).unwrap();
    let attaching = Instant::now();
    let refused = room
        .rimz()
        .args(["--mux", "tmux", "attach"])
        .bounded_output()
        .unwrap();
    writeln!(
        std::io::stderr().lock(),
        "unheld-room attach refusal took {:?}",
        attaching.elapsed()
    )
    .unwrap();
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success(),
        "reattach must not relaunch sidebars beside the held second room: {stderr}"
    );
    assert!(
        stderr.contains(&room.session_name)
            && stderr.contains(
                "already held by another running room (another multiplexer, or a renamed session)"
            )
            && stderr.contains("RimZ keeps one room per project")
            && stderr.contains("rimz attach")
            && stderr.contains("rimz reset --no-start"),
        "{stderr}"
    );
    assert!(room.tmux_sessions().contains(&room.session_name));
    assert!(room.sidebar_panes().is_empty());
    assert_eq!(
        std::fs::read(&paths.workspace_record).unwrap(),
        record_before
    );

    let mut reset = room.rimz();
    pin_zellij_shared_env(&room.env, &mut reset);
    let reset = reset
        .args(["--mux", "zellij", "reset", "--yes", "--no-start"])
        .bounded_output()
        .unwrap();
    assert!(
        reset.status.success(),
        "{}",
        String::from_utf8_lossy(&reset.stderr)
    );
    let attached = room
        .rimz()
        .args(["--mux", "tmux", "attach"])
        .bounded_output()
        .unwrap();
    assert!(
        attached.status.success(),
        "{}",
        String::from_utf8_lossy(&attached.stderr)
    );
    assert!(
        !room.sidebar_panes().is_empty(),
        "attach relaunches the sidebar"
    );
}

fn seed_recovery_agent(room: &TmuxRoom, live: bool) {
    use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};

    let store = room.env.store();
    let key = (
        rimz::ids::AgentKind::new_unchecked("claude"),
        rimz::ids::AgentSessionId::from("recoverable"),
    );
    std::fs::write(
        &store.paths().pending_recovery,
        serde_json::to_vec(&serde_json::json!({"version": 1, "agents": [key]})).unwrap(),
    )
    .unwrap();
    let mut observation =
        AgentLifecycleObservation::new(Some(key.1.clone()), LifecycleSignal::Registered);
    observation.worktree_path = Some(room.env.project_root.display().to_string());
    if live {
        observation.runtime_owner = Some(rimz::store::runtime::current_process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "recoverable",
        ));
    }
    store
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            room.env.workspace_id.clone(),
            &room.session_name,
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    rimz::store::live_roster::publish(&store.paths().live_roster, [key].into()).unwrap();
}

#[test]
fn attach_from_cwd_uses_live_backend_over_ambient_backend() {
    let Some(room) = TmuxRoom::start() else {
        return;
    };

    let output = room
        .rimz()
        .arg("attach")
        .env("ZELLIJ", "1")
        .bounded_output()
        .expect("run attach from cwd");

    assert!(
        output.status.success(),
        "attach from cwd should print successfully: {:?}",
        output.status,
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("tmux -S")
            && stdout.contains("attach")
            && stdout.contains(&room.session_name),
        "attach should target the live tmux room, got: {stdout}",
    );
    assert!(
        !stdout.contains("zellij"),
        "attach should not follow the ambient zellij env, got: {stdout}",
    );
}

#[test]
fn start_auto_attaches_to_live_zellij_room() {
    let Some(room) = ZellijRoom::start() else {
        return;
    };

    let output = room
        .rimz()
        .arg("start")
        .bounded_output()
        .expect("run auto start");

    assert!(
        output.status.success(),
        "auto start should print successfully: {:?}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("zellij attach") && stdout.contains(&room.session_name),
        "auto start should target the live zellij room, got: {stdout}",
    );
}

#[test]
fn attach_purges_corrupt_zellij_resurrection_cache() {
    let Some(room) = ZellijRoom::start() else {
        return;
    };
    // `ZellijRoom::rimz()` sets both `XDG_CACHE_HOME` and `HOME` to `home_root`.
    let cache_dir = crate::common::zellij_cache_dir(&room.env.home_root, &room.env.home_root)
        .join("contract_version_1/session_info")
        .join(&room.session_name);
    std::fs::create_dir_all(&cache_dir).expect("mkdir resurrection cache");
    std::fs::write(
        cache_dir.join("session-layout.kdl"),
        "layout { this is not kdl",
    )
    .expect("write corrupt resurrection layout");

    let output = room
        .rimz()
        .args(["attach", "--print"])
        .bounded_output()
        .expect("run printed attach");

    assert!(
        output.status.success(),
        "printed attach should succeed: {:?}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        !cache_dir.exists(),
        "attach must remove the corrupt resurrection cache before handing off to zellij",
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("zellij attach") && stdout.contains(&room.session_name),
        "attach should still print a usable zellij command, got: {stdout}",
    );
}

#[test]
fn reset_targets_live_backend_and_rebirths_on_default() {
    let Some(room) = ZellijRoom::start() else {
        return;
    };

    let output = room
        .rimz()
        .args(["reset", "--yes"])
        .bounded_output()
        .expect("run auto reset");

    assert!(
        output.status.success(),
        "auto reset should succeed: {:?}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        !room.zellij_sessions().contains(&room.session_name),
        "reset should tear down the live zellij room",
    );
    assert!(
        room.tmux_sessions().contains(&room.session_name),
        "reset should rebirth on the tmux default",
    );
}

#[test]
fn reset_explicit_rival_refuses_before_teardown() {
    let Some(room) = ZellijRoom::start() else {
        return;
    };

    let paths = room.env.state_path_for(&room.env.project_root);
    let archive_count_before = archive_entry_count(&paths.events_archive_dir);
    let output = room
        .rimz()
        .args(["--mux", "tmux", "reset", "--yes"])
        .bounded_output()
        .expect("run rival reset");

    assert!(
        !output.status.success(),
        "rival reset should fail: {:?}",
        output.status,
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "already held by another running room (another multiplexer, or a renamed session)"
        ) && stderr.contains("rimz attach")
            && stderr.contains(&room.session_name),
        "stderr should describe the held room, got: {stderr}",
    );
    assert!(
        room.zellij_sessions().contains(&room.session_name),
        "refused reset must leave the zellij room live",
    );
    assert!(
        !room.tmux_sessions().contains(&room.session_name),
        "refused reset must not birth a tmux room",
    );
    assert_eq!(
        archive_count_before,
        archive_entry_count(&paths.events_archive_dir),
        "refused reset must not archive room records",
    );
}

#[test]
fn reset_refuses_a_listed_unheld_room_when_another_room_holds() {
    use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};

    let Some(room) = ZellijRoom::start() else {
        return;
    };
    let runtime = room.env.runtime_paths();
    room.close_sidebars();
    assert!(room.zellij_sessions().contains(&room.session_name));

    let started = room
        .rimz()
        .args(["--mux", "tmux", "start", "--no-attach"])
        .bounded_output()
        .unwrap();
    assert!(started.status.success(), "{:?}", started);
    assert!(
        rimz::disk::lock::RoomLock::claim(&runtime.room_lock(), Duration::ZERO)
            .unwrap()
            .is_none(),
        "second room holds the workspace"
    );
    let pane = tmux_output(
        &room.env.runtime_root,
        &[
            "new-window",
            "-d",
            "-P",
            "-F",
            "#{pane_pid}",
            "-t",
            &room.session_name,
            "/bin/bash -c 'exec -a claude sleep 60'",
        ],
    );
    assert!(pane.status.success(), "{:?}", pane);
    let pid = String::from_utf8(pane.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let owner = rimz::pane::RuntimeOwner::new(
        rimz::pane::RuntimeOwnerKind::Agent,
        "survivor",
        pid,
        rimz::proc::process_start_token(pid),
    );
    assert_eq!(
        rimz::proc::process_liveness(pid, owner.process_start.as_deref()),
        rimz::proc::ProcessLiveness::Live
    );
    let mut observation =
        AgentLifecycleObservation::new(Some("survivor".into()), LifecycleSignal::Registered);
    observation.agent_name = Some("survivor".to_owned());
    observation.worktree_path = Some(room.env.project_root.display().to_string());
    observation.runtime_owner = Some(owner.clone());
    let store = room.env.store();
    store
        .append_event(&rimz::EventEnvelope::agent_lifecycle(
            room.env.workspace_id.clone(),
            &room.session_name,
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    let agents_before = store
        .runtime_projection(rimz::RuntimeScope::Runtime)
        .unwrap()
        .agents;
    assert_eq!(agents_before.len(), 1, "live agent is visible before reset");
    let record_before = std::fs::read(&store.paths().workspace_record).unwrap();
    let archives_before = archive_entry_count(&store.paths().events_archive_dir);

    let resetting = Instant::now();
    let refused = room
        .rimz()
        .args(["reset", "--yes", "--no-start"])
        .bounded_output()
        .unwrap();
    writeln!(
        std::io::stderr().lock(),
        "listed-unheld reset refusal took {:?}",
        resetting.elapsed()
    )
    .unwrap();
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success(),
        "reset must refuse the listed unheld room beside a held second room: {stderr}"
    );
    assert!(
        stderr.contains("already held by another running room"),
        "{stderr}"
    );
    assert!(room.zellij_sessions().contains(&room.session_name));
    assert!(room.tmux_sessions().contains(&room.session_name));
    assert_eq!(
        rimz::proc::process_liveness(pid, owner.process_start.as_deref()),
        rimz::proc::ProcessLiveness::Live
    );
    assert_eq!(
        store
            .runtime_projection(rimz::RuntimeScope::Runtime)
            .unwrap()
            .agents,
        agents_before,
        "refused reset keeps live agent records"
    );
    assert_eq!(
        std::fs::read(&store.paths().workspace_record).unwrap(),
        record_before
    );
    assert_eq!(
        archive_entry_count(&store.paths().events_archive_dir),
        archives_before
    );
    assert!(
        stderr.contains(&format!(
            "If this project's session is still open in another multiplexer, or you renamed it, close it from that multiplexer (or rename it back to `{}`), then run the command again.",
            room.session_name
        )),
        "{stderr}"
    );
}

#[test]
fn reset_refuses_an_unbirthable_default_rebirth_before_teardown() {
    if which::which("zellij").is_err() {
        crate::common::skip("zellij not on PATH");
        return;
    }
    let Some(room) = TmuxRoom::start() else {
        return;
    };
    std::fs::write(
        room.env.rimz_home().join("config.toml"),
        "[mux]\ndefault = \"zellij\"\n",
    )
    .expect("write machine config");

    let paths = room.env.state_path_for(&room.env.project_root);
    let archive_count_before = archive_entry_count(&paths.events_archive_dir);
    let output = room
        .rimz()
        .args(["reset", "--yes"])
        .env("ZELLIJ_SOCKET_DIR", format!("/tmp/{}", "x".repeat(140)))
        .bounded_output()
        .expect("run reset");

    assert!(
        !output.status.success(),
        "reset should refuse the zellij rebirth"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("export ZELLIJ_SOCKET_DIR=/tmp/zellij"),
        "stderr should carry the socket fix, got: {stderr}",
    );
    assert!(
        room.tmux_sessions().contains(&room.session_name),
        "refused reset must leave the tmux room live",
    );
    assert_eq!(
        archive_count_before,
        archive_entry_count(&paths.events_archive_dir),
        "refused reset must not archive room records",
    );
}

/// A room started from an agent's tree, whose `TMPDIR` is the agent's temp
/// unit, gives its panes the `TMPDIR` the launch saved, or none, and drops
/// the provider temp roots that launch pointed at the unit.
#[test]
fn a_room_started_from_an_agent_gives_panes_the_user_tmpdir() {
    for saved in ["user-tmp", ""] {
        let scratch = tempfile::tempdir().expect("scratch");
        let unit = scratch.path().join("unit");
        let user = scratch.path().join(saved);
        std::fs::create_dir_all(&unit).expect("mkdir unit");
        std::fs::create_dir_all(&user).expect("mkdir user tmp");
        let saved = if saved.is_empty() {
            String::new()
        } else {
            user.display().to_string()
        };
        let extra = [
            ("TMPDIR", unit.to_str().expect("utf8 unit")),
            ("RIMZ_USER_TMPDIR", saved.as_str()),
            ("CLAUDE_CODE_TMPDIR", unit.to_str().expect("utf8 unit")),
            ("RIMZ_TEMP_ROOT_KEYS", "CLAUDE_CODE_TMPDIR"),
        ];
        let expected = if saved.is_empty() {
            "unset|unset|unset|unset".to_owned()
        } else {
            format!("{saved}|unset|unset|unset")
        };
        let script = |marker: &Path| {
            format!(
                "printf '%s|%s|%s|%s' \"${{TMPDIR-unset}}\" \"${{RIMZ_USER_TMPDIR-unset}}\" \"${{CLAUDE_CODE_TMPDIR-unset}}\" \"${{RIMZ_TEMP_ROOT_KEYS-unset}}\" > '{}'; sleep 60",
                marker.display()
            )
        };

        if let Some(room) = TmuxRoom::start_with(&extra) {
            let marker = scratch.path().join("tmux-pane");
            let output = tmux_output(
                &room.env.runtime_root,
                &[
                    "new-window",
                    "-d",
                    "-t",
                    &room.session_name,
                    &script(&marker),
                ],
            );
            assert!(output.status.success(), "tmux new-window failed");
            assert_eq!(wait_for_marker(&marker), expected, "tmux, saved {saved:?}");
        }
        if let Some(room) = ZellijRoom::start_with(&extra) {
            let marker = scratch.path().join("zellij-pane");
            let status = room
                .zellij()
                .args(["--session", &room.session_name, "run", "--"])
                .args(["sh", "-c", &script(&marker)])
                .bounded_status()
                .expect("zellij run");
            assert!(status.success(), "zellij run failed");
            assert_eq!(
                wait_for_marker(&marker),
                expected,
                "zellij, saved {saved:?}"
            );
        }
    }
}

/// Every pane of a room carries the room's browser helper as `BROWSER` and the
/// user's own value in the save variable; a room born from inside another
/// room carries that room's saved value forward instead of saving its helper,
/// and a later start from a shell without `BROWSER` keeps the value of birth.
#[test]
fn a_room_gives_panes_the_browser_helper_and_saves_the_users_browser() {
    let user = [("BROWSER", "/usr/bin/firefox")];
    let nested = [
        ("BROWSER", "/run/outer/rimz-browser"),
        ("RIMZ_USER_BROWSER", "/opt/w3m"),
    ];
    for (extra, saved) in [(&user[..], "/usr/bin/firefox"), (&nested[..], "/opt/w3m")] {
        let scratch = tempfile::tempdir().expect("scratch");
        let script = |marker: &Path| {
            format!(
                "printf '%s|%s' \"${{BROWSER-unset}}\" \"${{RIMZ_USER_BROWSER-unset}}\" > '{}'; sleep 60",
                marker.display()
            )
        };
        let check = |mux: &str, env: &Env, seen: String| {
            let helper = env.state_path_for(&env.project_root).browser_helper;
            assert_eq!(seen, format!("{}|{saved}", helper.display()), "{mux}");
            let script = std::fs::read_to_string(&helper).expect("read browser helper");
            assert!(script.contains("remote open-url"), "{mux}: {script}");
        };
        if let Some(room) = TmuxRoom::start_with(extra) {
            let marker = scratch.path().join("tmux-pane");
            let output = tmux_output(
                &room.env.runtime_root,
                &[
                    "new-window",
                    "-d",
                    "-t",
                    &room.session_name,
                    &script(&marker),
                ],
            );
            assert!(output.status.success(), "tmux new-window failed");
            check("tmux", &room.env, wait_for_marker(&marker));
            room.open(&[]);
            let marker = scratch.path().join("tmux-pane-again");
            let output = tmux_output(
                &room.env.runtime_root,
                &[
                    "new-window",
                    "-d",
                    "-t",
                    &room.session_name,
                    &script(&marker),
                ],
            );
            assert!(output.status.success(), "tmux new-window failed");
            check("tmux again", &room.env, wait_for_marker(&marker));
        }
        if let Some(room) = ZellijRoom::start_with(extra) {
            let marker = scratch.path().join("zellij-pane");
            let status = room
                .zellij()
                .args(["--session", &room.session_name, "run", "--"])
                .args(["sh", "-c", &script(&marker)])
                .bounded_status()
                .expect("zellij run");
            assert!(status.success(), "zellij run failed");
            check("zellij", &room.env, wait_for_marker(&marker));
        }
    }
}

/// A reset rebuilds the room with its browser helper still in place, so a pane
/// born after it runs `$BROWSER` and reaches the user's own browser.
#[test]
fn a_reset_room_keeps_the_browser_helper_its_panes_run() {
    let scratch = tempfile::tempdir().expect("scratch");
    let log = scratch.path().join("opened.log");
    let browser = crate::common::write_path_shim(
        scratch.path(),
        "user-browser",
        &format!("printf '%s\\n' \"$1\" >> '{}'", log.display()),
    );
    let browser = browser.display().to_string();
    let extra = [("BROWSER", browser.as_str())];
    let script = |marker: &Path| {
        format!(
            "env -u SSH_CONNECTION -u SSH_TTY \"$BROWSER\" https://a.test/reset; \
             printf '%s|done' \"$?\" > '{}'; sleep 60",
            marker.display()
        )
    };
    if let Some(room) = TmuxRoom::start_with(&extra) {
        let reset = room
            .rimz()
            .args(["--mux", "tmux", "reset", "--yes"])
            .envs(extra)
            .bounded_output()
            .expect("run tmux reset");
        assert!(
            reset.status.success(),
            "{}",
            String::from_utf8_lossy(&reset.stderr)
        );
        let marker = scratch.path().join("tmux-pane");
        let output = tmux_output(
            &room.env.runtime_root,
            &[
                "new-window",
                "-d",
                "-t",
                &room.session_name,
                &script(&marker),
            ],
        );
        assert!(output.status.success(), "tmux new-window failed");
        assert_eq!(wait_for_marker(&marker), "0|done", "tmux");
        assert_eq!(
            std::fs::read_to_string(&log).expect("tmux opened log"),
            "https://a.test/reset\n"
        );
    }
    if let Some(room) = ZellijRoom::start_with(&extra) {
        // The teardown and the birth each get their own bound, as `ZellijRoom::start_with`
        // gives a birth: one `reset --yes` runs both inside one, which a loaded host outruns.
        for args in [["reset", "--yes", "--no-start"].as_slice(), &["start"]] {
            let output = room
                .rimz()
                .args(["--mux", "zellij"])
                .args(args)
                .envs(extra)
                .bounded_output()
                .unwrap_or_else(|error| panic!("run zellij {args:?}: {error}"));
            assert!(
                output.status.success(),
                "zellij {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let marker = scratch.path().join("zellij-pane");
        let status = room
            .zellij()
            .args(["--session", &room.session_name, "run", "--"])
            .args(["sh", "-c", &script(&marker)])
            .bounded_status()
            .expect("zellij run");
        assert!(status.success(), "zellij run failed");
        assert_eq!(wait_for_marker(&marker), "0|done", "zellij");
        assert!(
            std::fs::read_to_string(&log)
                .expect("zellij opened log")
                .ends_with("https://a.test/reset\n"),
        );
    }
}

#[test]
fn a_nested_room_gives_panes_only_its_own_mux_context() {
    let scratch = tempfile::tempdir().expect("scratch");
    let mut failures = Vec::new();
    let outer_zellij = [
        ("ZELLIJ", "0"),
        ("ZELLIJ_SESSION_NAME", "outer"),
        ("ZELLIJ_PANE_ID", "terminal_1"),
    ];
    if let Some(room) = TmuxRoom::start_with(&outer_zellij) {
        let marker = scratch.path().join("tmux-env");
        let doctor = scratch.path().join("tmux-doctor");
        let socket = rimz::mux::tmux::managed_server_socket_path_under(&room.env.runtime_root);
        let output = Command::new("tmux")
            .scrub_session_env()
            .envs(outer_zellij)
            .arg("-S")
            .arg(socket)
            .args(["new-window", "-d", "-t", &room.session_name])
            .arg(pane_mux_probe(&room.env, &marker, &doctor))
            .bounded_output()
            .expect("tmux new-window");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        check_pane_mux("tmux", &marker, &doctor, &mut failures);
    }
    let outer_tmux = [("TMUX", "/nonexistent,1,0"), ("TMUX_PANE", "%0")];
    if let Some(room) = ZellijRoom::start_with(&outer_tmux) {
        let marker = scratch.path().join("zellij-env");
        let doctor = scratch.path().join("zellij-doctor");
        let output = room
            .zellij()
            .envs(outer_tmux)
            .args(["--session", &room.session_name, "run", "--", "sh", "-c"])
            .arg(pane_mux_probe(&room.env, &marker, &doctor))
            .bounded_output()
            .expect("zellij run");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        check_pane_mux("zellij", &marker, &doctor, &mut failures);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_remote_room_keeps_client_context_out_of_panes() {
    let scratch = tempfile::tempdir().expect("scratch");
    let remote_env = [
        ("RIMZ_REMOTE_CLIENT_VERSION", env!("CARGO_PKG_VERSION")),
        ("RIMZ_REMOTE_LINEAGE", "test-remote-lineage"),
        ("RIMZ_REMOTE_RECONNECT", "1"),
        ("RIMZ_REMOTE_SUPERVISED", "1"),
        ("RIMZ_REMOTE_FORCE_VERSION", "1"),
        ("RIMZ_CLIENT_SIZE", "120x40"),
        ("RIMZ_OUTER_SCROLL_BRACKET", "1"),
    ];
    let socket_dir = scratch.path().join("sockets");
    let mut launch_env = remote_env.to_vec();
    launch_env.push(("ZELLIJ_SOCKET_DIR", socket_dir.to_str().unwrap()));
    let probe = |mux| {
        let marker = scratch.path().join(mux);
        format!(
            "env > {marker}; printf '|done' >> {marker}; sleep 60",
            marker = shlex::try_quote(&marker.to_string_lossy()).expect("shell quote marker"),
        )
    };
    let mut failures = Vec::new();
    let mut check = |mux, env: &Env, tmux_tmpdir: &Path| {
        let seen = wait_for_marker(&scratch.path().join(mux));
        let pane_env = seen
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect::<std::collections::BTreeMap<_, _>>();
        for (key, _) in remote_env {
            if let Some(value) = pane_env.get(key) {
                failures.push(format!("{mux} pane inherited {key}={value}"));
            }
        }
        for (key, value) in rimz::workspace::pin_env(&env.workspace_id, &env.project_root) {
            assert_eq!(
                pane_env.get(key.as_str()).copied(),
                Some(value.as_str()),
                "{mux}: {key}"
            );
        }
        assert_eq!(pane_env.get("TMUX_TMPDIR").copied(), tmux_tmpdir.to_str());
        assert_eq!(
            pane_env.get("ZELLIJ_SOCKET_DIR").copied(),
            socket_dir.to_str()
        );
    };
    if let Some(room) = TmuxRoom::start_with(&launch_env) {
        let output = tmux_output(
            &room.env.runtime_root,
            &["new-window", "-d", "-t", &room.session_name, &probe("tmux")],
        );
        assert!(output.status.success(), "{output:?}");
        check("tmux", &room.env, &room.tmux_tmpdir);
    }
    if let Some(room) = ZellijRoom::start_with(&launch_env) {
        let output = room
            .zellij()
            .env("ZELLIJ_SOCKET_DIR", &socket_dir)
            .args(["--session", &room.session_name, "run", "--", "sh", "-c"])
            .arg(probe("zellij"))
            .bounded_output()
            .expect("zellij run");
        assert!(output.status.success(), "{output:?}");
        check("zellij", &room.env, &room.tmux_tmpdir);
        let _ = room
            .zellij()
            .env("ZELLIJ_SOCKET_DIR", &socket_dir)
            .args(["delete-session", &room.session_name, "--force"])
            .bounded_output();
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_room_repairs_outer_mux_context_on_an_existing_tmux_server() {
    use rimz::mux::MuxBackend;

    let Some(room) = TmuxRoom::new() else {
        return;
    };
    let socket = rimz::mux::tmux::managed_server_socket_path_under(&room.env.runtime_root);
    std::fs::create_dir_all(socket.parent().expect("socket parent")).expect("mkdir socket dir");
    let output = Command::new("tmux")
        .scrub_session_env()
        .env("HOME", &room.env.home_root)
        .env("XDG_RUNTIME_DIR", &room.env.runtime_root)
        .env("SHELL", "/bin/sh")
        .envs([
            ("ZELLIJ", "0"),
            ("ZELLIJ_PANE_ID", "terminal_1"),
            ("ZELLIJ_SESSION_NAME", "outer"),
        ])
        .arg("-S")
        .arg(&socket)
        .args(["new-session", "-d", "-s", "pre-fix", "sleep 60"])
        .bounded_output()
        .expect("birth contaminated tmux server");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Inspect the original birth shell before room start can repurpose it as sidebar.
    let workspace = room.env.resolve_workspace(&room.env.project_root);
    let command = room.rimz();
    rimz::mux::TmuxBackend::with_socket(&socket)
        .ensure_session(&rimz::mux::SessionOptions {
            session_name: room.session_name.clone(),
            workspace_id: workspace.workspace_id,
            project_root: room.env.project_root.clone(),
            birth_env_keys: &[],
            extra_env: command
                .get_envs()
                .filter_map(|(key, value)| {
                    value.map(|value| {
                        (
                            key.to_string_lossy().into_owned(),
                            value.to_string_lossy().into_owned(),
                        )
                    })
                })
                .collect(),
            cwd: room.env.project_root.clone(),
            config: Default::default(),
            detected_size: None,
            truecolor: false,
        })
        .expect("ensure room on contaminated server");
    let first = tmux_output(
        &room.env.runtime_root,
        &[
            "display-message",
            "-p",
            "-t",
            &room.session_name,
            "#{pane_id} #{pane_pid}",
        ],
    );
    assert!(first.status.success());
    let first = String::from_utf8(first.stdout).unwrap();
    let (pane, pid) = first.trim().split_once(' ').expect("first pane identity");
    let marker = room.env.project_root.join("first-env");
    let doctor = room.env.project_root.join("first-doctor");
    assert!(
        tmux_output(
            &room.env.runtime_root,
            &[
                "send-keys",
                "-t",
                pane,
                "-l",
                &pane_mux_probe(&room.env, &marker, &doctor)
            ]
        )
        .status
        .success()
    );
    assert!(
        tmux_output(&room.env.runtime_root, &["send-keys", "-t", pane, "Enter"])
            .status
            .success()
    );
    let mut failures = Vec::new();
    check_pane_mux("tmux", &marker, &doctor, &mut failures);
    #[cfg(target_os = "linux")]
    {
        let pid = pid.parse().expect("first pane pid");
        for key in ["ZELLIJ", "ZELLIJ_PANE_ID", "ZELLIJ_SESSION_NAME"] {
            if let Some(value) = rimz::proc::env_var(pid, key) {
                failures.push(format!("first-window process inherited {key}={value}"));
            }
        }
        assert!(
            rimz::proc::env_var(pid, "TMUX").is_some(),
            "first pane's own tmux identity"
        );
        assert_eq!(rimz::proc::env_var(pid, "TMUX_PANE").as_deref(), Some(pane));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = pid;

    room.open(&[]);
    let marker = room.env.project_root.join("later-env");
    let doctor = room.env.project_root.join("later-doctor");
    assert!(
        tmux_output(
            &room.env.runtime_root,
            &[
                "new-window",
                "-d",
                "-t",
                &room.session_name,
                &pane_mux_probe(&room.env, &marker, &doctor)
            ]
        )
        .status
        .success()
    );
    check_pane_mux("tmux", &marker, &doctor, &mut failures);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn pane_mux_probe(env: &Env, marker: &Path, doctor: &Path) -> String {
    let command = env.rimz();
    let pinned_env = command
        .get_envs()
        .filter_map(|(key, value)| {
            value.map(|value| {
                shlex::try_quote(&format!(
                    "{}={}",
                    key.to_string_lossy(),
                    value.to_string_lossy()
                ))
                .expect("shell quote fixture env")
                .into_owned()
            })
        })
        .collect::<Vec<_>>()
        .join(" ");
    let host_path = std::env::var("PATH").expect("test PATH");
    let path = shlex::try_quote(&host_path).expect("shell quote PATH");
    // Write the probe body to a script so a typed invocation stays far under
    // the 4095-byte Linux canonical tty line limit regardless of host PATH or
    // fixture env size.
    let mut script = marker.as_os_str().to_os_string();
    script.push(".probe.sh");
    let script = PathBuf::from(script);
    let body = format!(
        "#!/bin/sh\nexport PATH={path}\nfor key in TMUX TMUX_PANE ZELLIJ ZELLIJ_PANE_ID ZELLIJ_SESSION_NAME; do\n  if value=$(printenv \"$key\"); then\n    printf '%s=%s\\n' \"$key\" \"$value\"\n  fi\ndone > {marker}\nenv {pinned_env} {rimz} doctor --json --no-log-text > {doctor}\nprintf '|done' >> {marker}\nsleep 60\n",
        marker = shlex::try_quote(&marker.to_string_lossy()).expect("shell quote marker"),
        doctor = shlex::try_quote(&doctor.to_string_lossy()).expect("shell quote doctor marker"),
        rimz =
            shlex::try_quote(&command.get_program().to_string_lossy()).expect("shell quote rimz"),
    );
    std::fs::write(&script, body).expect("write mux probe script");
    format!(
        "/bin/sh {}",
        shlex::try_quote(&script.to_string_lossy()).expect("shell quote probe script")
    )
}

fn check_pane_mux(mux: &str, marker: &Path, doctor: &Path, failures: &mut Vec<String>) {
    let seen = wait_for_marker(marker);
    let names = seen
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, _)| key)
        .collect::<Vec<_>>();
    let expected: &[&str] = match mux {
        "tmux" => &["TMUX", "TMUX_PANE"],
        "zellij" => &["ZELLIJ", "ZELLIJ_PANE_ID", "ZELLIJ_SESSION_NAME"],
        _ => unreachable!("the test drives only tmux and Zellij"),
    };
    if names != expected {
        failures.push(format!(
            "{mux} pane environment: expected {expected:?}, got {seen:?}"
        ));
    }
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(doctor).expect("doctor marker"))
            .expect("doctor JSON");
    let selected = &report["mux"]["ready"]["name"];
    if selected != mux {
        failures.push(format!(
            "{mux} pane resolved backend: expected {mux}, got {selected}"
        ));
    }
}

fn wait_for_marker(marker: &Path) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Ok(seen) = std::fs::read_to_string(marker)
            && seen.contains('|')
        {
            return seen;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "pane never wrote {}",
            marker.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn start_waits_for_delayed_tmux_sidebar_before_rival_admission() {
    if which::which("zellij").is_err() {
        crate::common::skip("zellij not on PATH");
        return;
    }
    let Some(room) = TmuxRoom::new() else {
        return;
    };
    let started = room
        .rimz()
        .args(["--mux", "tmux", "start"])
        .env("RIMZ_TEST_SIDEBAR_SUPERVISOR_HOLD_DELAY_MS", "4500")
        .bounded_output()
        .unwrap();
    assert!(started.status.success(), "{started:?}");
    assert!(
        rimz::disk::lock::RoomLock::claim(&room.env.runtime_paths().room_lock(), Duration::ZERO)
            .unwrap()
            .is_none(),
        "start must hand the room hold to its delayed sidebar before returning"
    );
    let mut rival = room.rimz();
    pin_zellij_shared_env(&room.env, &mut rival);
    let refused = rival
        .args(["--mux", "zellij", "start"])
        .bounded_output()
        .unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("already held by another running room")
    );
    let mut zellij = Command::new("zellij");
    zellij
        .scrub_session_env()
        .env("XDG_RUNTIME_DIR", &room.env.runtime_root)
        .env("RIMZ_HOME", room.env.rimz_home())
        .env("HOME", &room.env.home_root);
    pin_zellij_shared_env(&room.env, &mut zellij);
    let listed = zellij
        .args(["list-sessions", "--no-formatting"])
        .bounded_output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&listed.stdout);
    let stderr = String::from_utf8_lossy(&listed.stderr);
    assert!(
        listed.status.success()
            || stdout.contains("No active zellij sessions found")
            || stderr.contains("No active zellij sessions found"),
        "{listed:?}"
    );
    assert!(
        !stdout
            .lines()
            .filter_map(live_zellij_session_name)
            .any(|name| name == room.session_name),
        "refusal must not birth a zellij session"
    );
}

#[test]
fn start_reattaches_after_delayed_tmux_sidebar_without_another_birth() {
    let Some(room) = TmuxRoom::new() else {
        return;
    };
    let started = room
        .rimz()
        .args(["--mux", "tmux", "start"])
        .env("RIMZ_TEST_SIDEBAR_SUPERVISOR_HOLD_DELAY_MS", "4500")
        .bounded_output()
        .unwrap();
    assert!(started.status.success(), "{started:?}");
    // Pane ids exist before the sidebar's title or heartbeat does.
    let panes = || {
        tmux_output(
            &room.env.runtime_root,
            &[
                "list-panes",
                "-s",
                "-t",
                &room.session_name,
                "-F",
                "#{pane_id}",
            ],
        )
    };
    let before = panes();
    assert!(before.status.success(), "{before:?}");
    let reattached = room
        .rimz()
        .args(["--mux", "tmux", "start"])
        .bounded_output()
        .unwrap();
    assert!(reattached.status.success(), "{reattached:?}");
    let after = panes();
    assert!(after.status.success(), "{after:?}");
    assert_eq!(
        String::from_utf8_lossy(&after.stdout),
        String::from_utf8_lossy(&before.stdout),
        "reattach must not birth another sidebar pane"
    );
}

#[test]
fn start_waits_for_delayed_zellij_sidebar_before_rival_admission() {
    let Some(room) =
        ZellijRoom::start_with(&[("RIMZ_TEST_SIDEBAR_SUPERVISOR_HOLD_DELAY_MS", "4500")])
    else {
        return;
    };
    let refused = room
        .rimz()
        .args(["--mux", "tmux", "start"])
        .bounded_output()
        .unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("already held by another running room")
    );
    assert!(
        room.tmux_sessions().is_empty(),
        "refusal must not birth a tmux session"
    );
}

struct TmuxRoom {
    env: Env,
    session_name: String,
    tmux_tmpdir: PathBuf,
}

impl TmuxRoom {
    fn start() -> Option<Self> {
        Self::start_with(&[])
    }

    /// Start the room from a process carrying `extra` over the fixture env.
    fn start_with(extra: &[(&str, &str)]) -> Option<Self> {
        let room = Self::new()?;
        room.open(extra);
        Some(room)
    }

    fn new() -> Option<Self> {
        if which::which("tmux").is_err() {
            crate::common::skip("tmux not on PATH");
            return None;
        }
        let env = Env::new();
        let tmux_tmpdir = env.project_root.join("tmux");
        std::fs::create_dir_all(&tmux_tmpdir).expect("mkdir tmux tmpdir");
        let workspace = env.resolve_workspace(&env.project_root);
        let session_name = workspace.session_name;

        Some(Self {
            env,
            session_name,
            tmux_tmpdir,
        })
    }

    fn open(&self, extra: &[(&str, &str)]) {
        let output = self
            .rimz()
            .args(["--mux", "tmux", "start"])
            .envs(extra.iter().copied())
            .bounded_output()
            .expect("run tmux start");
        assert!(
            output.status.success(),
            "tmux start failed: {}",
            String::from_utf8_lossy(&output.stderr),
        );
        let room_lock = self.env.runtime_paths().room_lock();
        assert!(
            rimz::disk::lock::RoomLock::claim(&room_lock, Duration::ZERO)
                .expect("probe tmux room hold")
                .is_none(),
            "tmux room must be held when start returns"
        );
    }

    fn rimz(&self) -> Command {
        let mut cmd = self.env.rimz();
        cmd.env("TMUX_TMPDIR", &self.tmux_tmpdir);
        cmd
    }

    fn sidebar_panes(&self) -> Vec<String> {
        let output = tmux_output(
            &self.env.runtime_root,
            &[
                "list-panes",
                "-s",
                "-t",
                &self.session_name,
                "-F",
                "#{pane_id} #{||:#{==:#{pane_title},rimz-sidebar},#{m:* sidebar serve*,#{pane_start_command}}}",
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_suffix(" 1").map(ToOwned::to_owned))
            .collect()
    }

    fn close_sidebars(&self) {
        // Each window's sidebar (including background views such as `dashboard`)
        // starts asynchronously after birth and may attach or take its title
        // after the first heartbeat lets `rimz start` return.
        let mut saw_sidebar = false;
        let mut killed = std::collections::BTreeSet::new();
        let room_lock = self.env.runtime_paths().room_lock();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let sidebars = self.sidebar_panes();
            if !sidebars.is_empty() {
                saw_sidebar = true;
            }
            for pane in &sidebars {
                if killed.insert(pane.clone()) {
                    let output = tmux_output(&self.env.runtime_root, &["kill-pane", "-t", pane]);
                    assert!(
                        output.status.success(),
                        "kill-pane {pane}: {}",
                        String::from_utf8_lossy(&output.stderr),
                    );
                }
            }
            if saw_sidebar
                && sidebars.is_empty()
                && rimz::disk::lock::RoomLock::claim(&room_lock, Duration::ZERO)
                    .expect("probe tmux room release")
                    .is_some()
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{}",
                if saw_sidebar {
                    "closed sidebars never released the room"
                } else {
                    "initial room must have a sidebar"
                },
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn tmux_sessions(&self) -> Vec<String> {
        let output = tmux_output(
            &self.env.runtime_root,
            &["list-sessions", "-F", "#{session_name}"],
        );
        assert!(
            output.status.success(),
            "tmux list-sessions failed: {}",
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    }
}

impl Drop for TmuxRoom {
    fn drop(&mut self) {
        let _ = tmux_output(&self.env.runtime_root, &["kill-server"]);
    }
}

struct ZellijRoom {
    env: Env,
    session_name: String,
    tmux_tmpdir: PathBuf,
}

impl ZellijRoom {
    fn start() -> Option<Self> {
        Self::start_with(&[])
    }

    /// Start the room from a process carrying `extra` over the fixture env.
    fn start_with(extra: &[(&str, &str)]) -> Option<Self> {
        if which::which("zellij").is_err() {
            crate::common::skip("zellij not on PATH");
            return None;
        }
        if which::which("tmux").is_err() {
            crate::common::skip("tmux not on PATH");
            return None;
        }
        let env = Env::new();
        let tmux_tmpdir = env.project_root.join("tmux");
        std::fs::create_dir_all(&tmux_tmpdir).expect("mkdir tmux tmpdir");
        let workspace = env.resolve_workspace(&env.project_root);
        let session_name = workspace.session_name;

        let output = {
            let mut cmd = env.rimz();
            pin_zellij_shared_env(&env, &mut cmd);
            cmd.args(["--mux", "zellij", "start"])
                .env("TMUX_TMPDIR", &tmux_tmpdir)
                .envs(extra.iter().copied())
                .bounded_output()
                .expect("run zellij start")
        };
        assert!(
            output.status.success(),
            "zellij start failed: {}",
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(
            rimz::disk::lock::RoomLock::claim(&env.runtime_paths().room_lock(), Duration::ZERO)
                .expect("probe zellij room hold")
                .is_none(),
            "zellij room must be held when start returns"
        );

        Some(Self {
            env,
            session_name,
            tmux_tmpdir,
        })
    }

    fn rimz(&self) -> Command {
        let mut cmd = self.env.rimz();
        pin_zellij_shared_env(&self.env, &mut cmd);
        cmd.env("TMUX_TMPDIR", &self.tmux_tmpdir);
        cmd
    }

    fn close_sidebars(&self) {
        let runtime = self.env.runtime_paths();
        let room_lock = runtime.room_lock();
        let mut saw_sidebar = false;
        let mut closed = std::collections::HashSet::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let sidebars: Vec<_> =
                rimz::wakeup::heartbeat::read_current_heartbeats(&runtime.heartbeat_dir)
                    .unwrap()
                    .into_iter()
                    .filter(|(_, heartbeat)| {
                        heartbeat.mux == rimz::ids::MuxName::Zellij
                            && heartbeat.session_name == self.session_name
                    })
                    .map(|(_, heartbeat)| heartbeat.pane_id.expect("sidebar has a pane"))
                    .collect();
            if !sidebars.is_empty() {
                saw_sidebar = true;
            }
            for pane in &sidebars {
                if closed.insert(pane.clone()) {
                    let result = self
                        .zellij()
                        .args([
                            "--session",
                            &self.session_name,
                            "action",
                            "close-pane",
                            "--pane-id",
                            pane.raw(),
                        ])
                        .bounded_output()
                        .unwrap();
                    assert!(result.status.success(), "{result:?}");
                }
            }
            if saw_sidebar
                && rimz::disk::lock::RoomLock::claim(&room_lock, Duration::ZERO)
                    .expect("probe zellij room release")
                    .is_some()
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{}",
                if saw_sidebar {
                    "closed sidebars release the room"
                } else {
                    "initial room has a sidebar"
                },
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn zellij_sessions(&self) -> Vec<String> {
        let output = self
            .zellij()
            .args(["list-sessions", "--no-formatting"])
            .bounded_output()
            .expect("list zellij sessions");
        if !output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stdout.contains("No active zellij sessions found")
                || stderr.contains("No active zellij sessions found")
            {
                return Vec::new();
            }
        }
        assert!(
            output.status.success(),
            "zellij list-sessions failed: {}",
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(live_zellij_session_name)
            .collect()
    }

    fn tmux_sessions(&self) -> Vec<String> {
        let output = tmux_output(
            &self.env.runtime_root,
            &["list-sessions", "-F", "#{session_name}"],
        );
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("no server running") || stderr.contains("error connecting") {
                return Vec::new();
            }
        }
        assert!(
            output.status.success(),
            "tmux list-sessions failed: {}",
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    }

    fn zellij(&self) -> Command {
        let mut cmd = Command::new("zellij");
        cmd.scrub_session_env()
            .env("XDG_RUNTIME_DIR", &self.env.runtime_root)
            .env("RIMZ_HOME", self.env.rimz_home())
            .env("XDG_STATE_HOME", self.env.state_root())
            .env("XDG_CONFIG_HOME", self.env.config_root())
            .env("XDG_CACHE_HOME", &self.env.home_root)
            .env("HOME", &self.env.home_root)
            .env("TMPDIR", &self.env.home_root);
        cmd
    }
}

fn pin_zellij_shared_env(env: &Env, cmd: &mut Command) {
    cmd.env("XDG_CACHE_HOME", &env.home_root)
        .env("TMPDIR", &env.home_root);
}

impl Drop for ZellijRoom {
    fn drop(&mut self) {
        let _ = self
            .zellij()
            .args(["delete-session", &self.session_name, "--force"])
            .bounded_output();
        let socket = rimz::mux::tmux::managed_server_socket_path_under(&self.env.runtime_root);
        let _ = Command::new("tmux")
            .scrub_session_env()
            .arg("-S")
            .arg(socket)
            .arg("kill-server")
            .bounded_output();
    }
}

fn live_zellij_session_name(line: &str) -> Option<String> {
    let clean = line.trim();
    let name = clean.split_whitespace().next()?;
    (!clean.contains("EXITED")).then(|| name.to_owned())
}

fn archive_entry_count(dir: &Path) -> usize {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries.count(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
        Err(err) => panic!("read archive dir {}: {err}", dir.display()),
    }
}

/// Query the same server `rimz` uses: the managed endpoint derived from the
/// room's runtime root. `TMUX_TMPDIR` no longer decides where RimZ's sessions
/// live, so isolating on it alone would inspect an empty default server.
fn tmux_output(runtime_root: &Path, args: &[&str]) -> std::process::Output {
    let socket = rimz::mux::tmux::managed_server_socket_path_under(runtime_root);
    Command::new("tmux")
        .scrub_session_env()
        .arg("-S")
        .arg(&socket)
        .args(args)
        .bounded_output()
        .expect("spawn tmux")
}
