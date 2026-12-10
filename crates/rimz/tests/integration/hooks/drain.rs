use super::*;
use crate::common::append_frame;
use rimz::agents::LifecycleSignal;
use rimz::disk::lock::WorkspaceLock;
use rimz::ids::{AgentKind, EventId};
use rimz::store::event::EventKind;
use rimz::store::ingress::{self, HookDrainCursor, HookIngress};
use rimz::store::writer::AgentLifecycleIntent;
use std::collections::BTreeMap;

fn diag_log_path(env: &Env) -> std::path::PathBuf {
    rimz::diag::DiagSink::under(
        env.store().paths().root.clone(),
        env.workspace_id.clone(),
        "unused",
        None,
    )
    .log_path()
    .unwrap()
}

fn stop_frame(env: &Env) -> HookIngress {
    let command = env.hook_command("claude");
    let mut captured: BTreeMap<_, _> = command
        .get_envs()
        .filter_map(|(key, value)| {
            value.map(|value| {
                (
                    key.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
        })
        .collect();
    captured.extend([
        ("RIMZ_AGENT_PID".into(), env.agent_owner_pid().to_string()),
        ("RIMZ_WORKSPACE_ID".into(), env.workspace_id.to_string()),
        (
            "RIMZ_PROJECT_ROOT".into(),
            env.project_root.display().to_string(),
        ),
    ]);
    HookIngress {
        soft_compact_claim: None,
        boot_id: rimz::proc::boot_id(),
        schema_version: "1".into(),
        event_id: EventId::new(),
        ts: Timestamp::now(),
        source: AgentKind::new_unchecked("claude"),
        event: Some("Stop".into()),
        payload: json!({"session_id": "drain-session", "last_assistant_message": "finished"})
            .to_string(),
        cwd: env.project_root.clone(),
        hook_pid: std::process::id(),
        env: captured,
    }
}

fn append_stop(env: &Env) -> (HookIngress, u64) {
    append_frame(env, stop_frame(env))
}

#[test]
fn ordinary_lifecycle_apply_loads_no_machine_config() {
    let env = Env::new();
    env.record(&env.project_root);
    run_claude_lifecycle(
        &env,
        json!({"hook_event_name": "SessionStart", "session_id": "drain-session"}),
    );
    let loads = env.home_root.join("machine-config-loads");
    std::fs::write(&loads, "").unwrap();
    let mut frame = stop_frame(&env);
    frame.event = Some("PostToolUse".into());
    frame.payload = json!({
        "session_id": "drain-session", "tool_name": "Bash",
        "tool_input": {"command": "cargo check"}, "tool_response": "ok",
    })
    .to_string();
    let mut command = env.rimz();
    command
        .args(["hooks", "apply"])
        .env("RIMZ_TEST_MACHINE_CONFIG_LOAD_LOG", &loads)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = env
        .spawn_payload(command, &serde_json::to_string(&frame).unwrap())
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let activity =
        rimz::agent_activity::read_for_keys(&env.runtime_paths(), [("claude", "drain-session")]);
    assert_eq!(activity.len(), 1, "{activity:?}");
    assert_eq!(activity[0].at, frame.ts);
    assert_eq!(
        std::fs::read_to_string(&loads).unwrap(),
        "",
        "ordinary lifecycle applies must not build the full machine config"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn a_simulated_reboot_drops_pending_frames_and_fresh_frames_apply_once() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let marker = EventId::new();
    rimz::diag::DiagSink::under(
        store.paths().root.clone(),
        env.workspace_id.clone(),
        "session",
        None,
    )
    .emit(rimz::diag::record::DiagEvent::HookDrainLag {
        ingress: marker.clone(),
        hook_event: Some("Stop".into()),
        lag_ms: 60_000,
        pending_bytes: 1,
    });
    let mut old_ids = Vec::new();
    for _ in 0..6000 {
        let mut wire = serde_json::to_value(stop_frame(&env)).unwrap();
        wire["boot_id"] = json!("a-previous-boot");
        let frame: HookIngress = serde_json::from_value(wire).unwrap();
        old_ids.push(frame.event_id.clone());
        append_frame(&env, frame);
    }
    // Prevent a spawned drainer from winning the election so --once drains inline
    // and writes timing records to its own stderr.
    let spawning =
        WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_spawn_lock()).unwrap();
    let output = env
        .rimz()
        .args(["hooks", "drain", "--project-root"])
        .arg(&env.project_root)
        .arg("--once")
        .env("RIMZ_TEST_HOOK_DRAIN_TIMING", "1")
        .output()
        .unwrap();
    drop(spawning);
    assert!(output.status.success(), "{output:?}");
    let events = rimz::store::event_log::read_all(&env.store().paths().events_log).unwrap();
    assert!(
        events.iter().all(|event| !event
            .ingress
            .as_ref()
            .is_some_and(|id| old_ids.contains(id))),
        "pre-reboot frames must not apply"
    );
    assert!(
        timing_records(&output.stderr).is_empty(),
        "dropped frames are not claimed timing samples"
    );
    let records = std::fs::read_to_string(diag_log_path(&env))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(
        records.iter().any(|record| {
            record["event"]["kind"] == "hook_drain_lag"
                && record["event"]["ingress"] == marker.to_string()
        }),
        "a reboot backlog must not evict its pre-drain evidence"
    );
    let drops = records
        .iter()
        .filter(|record| record["event"]["kind"] == "hook_ingress_dropped")
        .collect::<Vec<_>>();
    assert_eq!(drops.len(), 1);
    assert_eq!(
        drops[0]["event"],
        json!({
            "kind": "hook_ingress_dropped", "dropped": old_ids.len(),
            "first_ingress": old_ids.first().unwrap(),
            "last_ingress": old_ids.last().unwrap(),
        })
    );
    assert_eq!(
        drops
            .iter()
            .map(|record| record["event"]["dropped"].as_u64().unwrap())
            .sum::<u64>(),
        6000
    );
    let (fresh, _) = append_stop(&env);
    for _ in 0..2 {
        let output = env
            .rimz()
            .args(["hooks", "drain", "--project-root"])
            .arg(&env.project_root)
            .arg("--once")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let events = rimz::store::event_log::read_all(&env.store().paths().events_log).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.ingress.as_ref() == Some(&fresh.event_id)
                && matches!(event.kind(), EventKind::AgentLifecycle(_)))
            .count(),
        1
    );
}

#[test]
#[cfg(target_os = "linux")]
fn spawned_drainer_uses_the_room_binary() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let binary = env.rimz_bin();
    // Keep the hard link on the binary's filesystem, even with a separate TMPDIR.
    let binaries = tempfile::tempdir_in(binary.parent().unwrap()).unwrap();
    let room_binary = binaries.path().join("room-rimz");
    std::fs::hard_link(binary, &room_binary).unwrap();
    let _ = std::fs::remove_file(&store.paths().room_bin);
    std::os::unix::fs::symlink(&room_binary, &store.paths().room_bin).unwrap();
    let mut hook = env.hook_command("claude");
    hook.env_remove("RIMZ_BIN");
    let output = env
        .spawn_payload(
            hook,
            &json!({"hook_event_name":"Stop", "session_id":"room-binary"}).to_string(),
        )
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let connection = drainer_connection(&store, None);
    let pid = nix::sys::socket::getsockopt(&connection, nix::sys::socket::sockopt::PeerCredentials)
        .unwrap()
        .pid();
    assert_eq!(
        std::fs::read_link(format!("/proc/{pid}/exe")).unwrap(),
        room_binary,
        "the hook must elect the room's binary, not its own"
    );
}

fn reload_command(env: &Env, binary: &std::path::Path) -> Command {
    let workspace = env.resolve_workspace(&env.project_root);
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        Vec::new(),
    );
    for (path, mut heartbeat) in
        rimz::wakeup::heartbeat::read_current_heartbeats(&env.runtime_paths().heartbeat_dir)
            .unwrap()
    {
        heartbeat.build = Some(rimz::build_id::of_file(binary).unwrap());
        rimz::disk::atomic::write_temp_then_rename_cache(&path, &heartbeat).unwrap();
        crate::common::room::date_heartbeat_as_live(&path);
    }
    let mut command = env.rimz_at(binary);
    command
        .arg("reload")
        .env_remove("RIMZ_BIN")
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env(
            "RIMZ_TEST_ZELLIJ_LOG",
            env.project_root.join("reload.trace"),
        )
        .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", &workspace.session_name)
        // Bare reload's mount pass lists the room; it already has its sidebar.
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            crate::common::room::MATERIALIZED_ROOM_PANES,
        )
        .env("RIMZ_TEST_SKIP_STATS_RELOAD", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

#[test]
fn reload_does_not_start_an_absent_drainer() {
    use crate::common::CommandTimeoutExt;

    let env = Env::new();
    env.record(&env.project_root);
    let output = reload_command(&env, &env.rimz_bin())
        .bounded_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        WorkspaceLock::try_acquire(&env.runtime_paths().hook_drainer_lock())
            .unwrap()
            .is_some()
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("hook drainer"));
}

#[test]
#[cfg(target_os = "linux")]
fn reload_replaces_the_drainer_after_its_inflight_frame() {
    use std::os::unix::fs::MetadataExt as _;
    use std::os::unix::net::UnixListener;

    let env = Env::new();
    // Build B sits where reload stages it, so staging reuses it: a clone of a
    // just-written binary waits on the filesystem inside reload's window.
    let builds = crate::common::builds::RoomBuilds::new(&env);
    let store = env.store();
    let first_id = rimz::build_id::of_file(&builds.first).unwrap();
    let second = &builds.second;
    let second_id = rimz::build_id::of_file(second).unwrap();
    let staged = std::fs::metadata(second).unwrap();

    let mut hook = env.hook_command("claude");
    hook.env_remove("RIMZ_BIN");
    let output = env
        .spawn_payload(
            hook,
            &json!({"hook_event_name":"Stop", "session_id":"reload-trigger"}).to_string(),
        )
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let mut connection = drainer_connection(&store, None);
    let before =
        nix::sys::socket::getsockopt(&connection, nix::sys::socket::sockopt::PeerCredentials)
            .unwrap()
            .pid();
    assert_eq!(
        rimz::build_id::of_file(std::path::Path::new(&format!("/proc/{before}/exe"))).unwrap(),
        first_id
    );
    assert!(
        WorkspaceLock::try_acquire(&store.runtime_paths().hook_drainer_lock())
            .unwrap()
            .is_none()
    );
    // Finish reload's staging before starting the apply barrier's timeout.
    // The spawn lock holds its stop request until a frame is in flight.
    let spawning =
        WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_spawn_lock()).unwrap();
    let mut reload = reload_command(&env, second).spawn().unwrap();
    wait_for_readiness(
        &store,
        Some(&mut reload),
        "reload never recorded build B",
        || (rimz::build_id::of_file(&store.paths().room_bin).unwrap() == second_id).then_some(()),
    );
    let recorded = std::fs::metadata(&store.paths().room_bin).unwrap();
    assert_eq!(
        (recorded.dev(), recorded.ino()),
        (staged.dev(), staged.ino()),
        "stage_build_under copied the pre-staged build again"
    );
    let barrier_path = store.runtime_paths().sock_dir.join("reload-apply.sock");
    let barrier = UnixListener::bind(&barrier_path).unwrap();
    let mut frame = stop_frame(&env);
    frame.env.insert(
        "RIMZ_TEST_HOOK_APPLY".into(),
        barrier_path.display().to_string(),
    );
    let (_, through) = append_frame(&env, frame);
    writeln!(
        connection,
        "{}",
        json!({"through": through, "reply_for": null})
    )
    .unwrap();
    let mut release = apply_barrier(&store, None, &barrier, "apply never reached its barrier");
    drop(spawning);
    wait_for_readiness(
        &store,
        Some(&mut reload),
        "reload never requested a frame-boundary stop",
        || {
            WorkspaceLock::try_acquire(&store.runtime_paths().hook_drainer_spawn_lock())
                .unwrap()
                .is_none()
                .then_some(())
        },
    );
    let mut pending = stop_frame(&env);
    pending.payload =
        json!({"session_id":"reload-pending", "last_assistant_message":"finished"}).to_string();
    append_frame(&env, pending);
    let (frames, _) = ingress::read_from_offset(store.paths(), 0).unwrap();
    release.write_all(&[1]).unwrap();
    let output = reload.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(report.contains("✓ 1 room on rimz"), "{output:?}");
    assert!(!report.contains("hook drainer"), "{output:?}");
    let successor = drainer_connection(&store, None);
    let after =
        nix::sys::socket::getsockopt(&successor, nix::sys::socket::sockopt::PeerCredentials)
            .unwrap()
            .pid();
    assert_ne!(
        before, after,
        "reload must replace the lock-holding process"
    );
    assert!(
        WorkspaceLock::try_acquire(&store.runtime_paths().hook_drainer_lock())
            .unwrap()
            .is_none()
    );
    assert_eq!(
        rimz::build_id::of_file(std::path::Path::new(&format!("/proc/{after}/exe"))).unwrap(),
        second_id
    );
    wait_for_readiness(
        &store,
        None,
        "successor did not apply every frame exactly once",
        || {
            let cursor = ingress::read_cursor(store.paths()).unwrap();
            let length = std::fs::metadata(&store.paths().hook_ingress_log)
                .unwrap()
                .len();
            (frames
                .iter()
                .all(|(frame, _)| derived(&env, &frame.event_id).len() == 1)
                && cursor.applied == length)
                .then_some(())
        },
    );
}

#[test]
fn entitlement_marker_marks_the_recorded_login_but_replayed_drain_does_not() {
    for replay in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        crate::common::wait::register_agent(
            &env,
            "drain-session",
            "work-launch",
            "worker",
            rimz::agents::LaunchParams {
                login: Some("work".parse().unwrap()),
                ..Default::default()
            },
        );
        let row = env
            .store()
            .snapshot_cached()
            .unwrap()
            .agents
            .iter()
            .find(|row| row.agent_id.as_str() == "drain-session")
            .cloned()
            .unwrap();
        assert_eq!(row.login_key().to_string(), "claude@work");
        let mut frame = stop_frame(&env);
        frame.event = Some("StopFailure".into());
        frame.payload = json!({"session_id":"drain-session", "error":"billing_error", "last_assistant_message":"Subscription access denied"}).to_string();
        if replay {
            let transcript = env.project_root.join("entitlement-error.jsonl");
            std::fs::write(
                &transcript,
                json!({
                    "type":"assistant", "isApiErrorMessage":true, "error":"billing_error",
                    "timestamp":Timestamp::now().to_string(),
                    "message":{"content":[{"type":"text","text":"Subscription access denied"}]}
                })
                .to_string(),
            )
            .unwrap();
            frame.event = Some("Stop".into());
            frame.payload =
                json!({"session_id":"drain-session", "transcript_path":transcript}).to_string();
        }
        let (frame, _) = append_frame(&env, frame);
        if replay {
            kill_apply_after_locked_phase(&env);
            assert!(
                !derived(&env, &frame.event_id).is_empty(),
                "a replay fixture must have a committed lifecycle envelope"
            );
        }
        once(&env);
        let cache = std::fs::read(env.runtime_paths().shared_credits_path())
            .ok()
            .map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).unwrap());
        if replay {
            assert!(cache.is_none(), "replay must not write credits: {cache:?}");
        } else {
            let cache = cache.unwrap_or_default();
            assert!(
                cache["logins"]["claude@work"]["entitlement"]["lapsed"]["since_ms"]
                    .as_u64()
                    .is_some_and(|since| since > 0),
                "{cache}"
            );
            assert!(cache["logins"]["claude@default"].is_null());
        }
    }
}

#[test]
fn hook_ignores_non_utf8_environment_outside_the_allowlist() {
    use std::os::unix::ffi::OsStringExt;

    let env = Env::new();
    env.record(&env.project_root);
    let mut hook = env.hook_command("claude");
    hook.args(["--event", "Stop"])
        .env("RIMZ_WORKSPACE_ID", env.workspace_id.as_str())
        .env("RIMZ_PROJECT_ROOT", &env.project_root)
        .env(
            "UNRELATED_BINARY_VALUE",
            std::ffi::OsString::from_vec(vec![0xff]),
        )
        .env(std::ffi::OsString::from_vec(vec![0xff]), "ignored");
    let output = env
        .spawn_payload(hook, &stop_frame(&env).payload)
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    env.drain_hooks();
    assert!(
        env.read_events()
            .iter()
            .any(|event| event.ingress.is_some())
    );
}

#[test]
fn pinned_hook_appends_from_a_deleted_working_directory() {
    let env = Env::new();
    env.record(&env.project_root);
    let cwd = env.project_root.join("removed-checkout");
    std::fs::create_dir(&cwd).unwrap();
    let mut hook = env.hook_command("claude");
    hook.args(["--event", "Stop"])
        .env("RIMZ_WORKSPACE_ID", env.workspace_id.as_str())
        .env("RIMZ_PROJECT_ROOT", &env.project_root)
        .env("PWD", &cwd);
    let mut removed_cwd_hook = Command::new("/bin/sh");
    removed_cwd_hook
        .args(["-c", "rmdir \"$PWD\" && exec \"$@\"", "deleted-cwd"])
        .arg(hook.get_program())
        .args(hook.get_args())
        .envs(
            hook.get_envs()
                .filter_map(|(key, value)| value.map(|value| (key, value))),
        )
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = env
        .spawn_payload(removed_cwd_hook, &stop_frame(&env).payload)
        .wait_with_output()
        .unwrap();
    assert!(
        output.status.success(),
        "a pinned hook must survive a removed cwd: {output:?}"
    );
    env.drain_hooks();
    assert!(
        env.read_events()
            .iter()
            .any(|event| event.ingress.is_some())
    );
}

#[test]
fn queued_frame_with_a_deleted_cwd_applies_from_the_project_root() {
    let env = Env::new();
    env.record(&env.project_root);
    let cwd = env.project_root.join("removed-checkout");
    std::fs::create_dir(&cwd).unwrap();
    let mut frame = stop_frame(&env);
    frame.cwd = cwd.clone();
    let (frame, _) = append_frame(&env, frame);
    std::fs::remove_dir(&cwd).unwrap();
    once(&env);
    assert!(
        !derived(&env, &frame.event_id).is_empty(),
        "a vanished checkout must not drop the frame"
    );
}

#[test]
fn drainer_truncates_a_torn_ingress_tail_and_records_the_repair() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let (frame, _) = append_stop(&env);
    rimz::disk::atomic::append_record_bytes(&store.paths().hook_ingress_log, b"20 deadbeef {")
        .unwrap();
    let _output = drain_command(&env).arg("--once").output().unwrap();
    assert!(!derived(&env, &frame.event_id).is_empty());
    assert_eq!(
        std::fs::metadata(&store.paths().hook_ingress_log)
            .unwrap()
            .len(),
        0,
        "a torn tail must not keep pending ingress stuck forever"
    );
    let diagnostics = std::fs::read_to_string(diag_log_path(&env)).unwrap_or_default();
    assert!(
        diagnostics.contains("hook_ingress_truncated"),
        "{diagnostics}"
    );
}

#[test]
fn drainer_resyncs_corrupt_ingress_and_applies_following_frames() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    rimz::disk::atomic::append_record_bytes(&store.paths().hook_ingress_log, b"20 deadbeef {1")
        .unwrap();
    let (fused, _) = append_stop(&env);
    let (first, _) = append_stop(&env);
    let (second, _) = append_stop(&env);
    let _output = drain_command(&env).arg("--once").output().unwrap();
    for frame in [fused, first, second] {
        assert!(
            !derived(&env, &frame.event_id).is_empty(),
            "good ingress after corruption must still apply: {}",
            frame.event_id
        );
    }
    assert_eq!(
        std::fs::metadata(&store.paths().hook_ingress_log)
            .unwrap()
            .len(),
        0
    );
    let diagnostics = std::fs::read_to_string(diag_log_path(&env)).unwrap_or_default();
    assert!(
        diagnostics.contains("hook_ingress_skipped"),
        "{diagnostics}"
    );
}

#[test]
fn delayed_apply_records_lag_and_remaining_ingress_bytes() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut first = stop_frame(&env);
    first.ts = Timestamp::now() - std::time::Duration::from_secs(60);
    let (first, _) = append_frame(&env, first);
    let mut second = stop_frame(&env);
    second.ts = first.ts;
    let (second, log_end) = append_frame(&env, second);
    once(&env);
    let path = diag_log_path(&env);
    assert!(path.is_file(), "delayed apply needs durable lag evidence");
    let records: Vec<serde_json::Value> = std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|record: &serde_json::Value| record["event"]["kind"] == "hook_drain_lag")
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(
        record["session_name"],
        env.resolve_workspace(&env.project_root).session_name
    );
    assert_eq!(record["event"]["ingress"], first.event_id.as_str());
    assert_eq!(record["event"]["hook_event"], "Stop");
    assert_eq!(record["event"]["pending_bytes"], log_end);
    assert!(record["event"]["lag_ms"].as_u64().unwrap() >= 60_000);
    for frame in [&first, &second] {
        assert!(!derived(&env, &frame.event_id).is_empty());
    }
}

#[test]
fn failed_apply_leaves_a_durable_diagnostic() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut frame = stop_frame(&env);
    frame.payload = "{".into();
    let (frame, _) = append_frame(&env, frame);
    once(&env);
    let path = diag_log_path(&env);
    assert!(
        path.is_file(),
        "a dropped frame needs durable diagnostic evidence"
    );
    let diagnostics = std::fs::read_to_string(path).unwrap();
    assert!(
        diagnostics.contains("hook_apply_failed") && diagnostics.contains(frame.event_id.as_str()),
        "{diagnostics}"
    );
}

fn timing_records(bytes: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|record| record.get("hook_drain_timing").cloned())
        .collect()
}

#[test]
fn timing_is_published_only_after_the_applied_cursor() {
    use std::io::Write as _;
    use std::os::unix::net::UnixListener;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let (frame, _) = append_stop(&env);
    let barrier = store.runtime_paths().sock_dir.join("timing.sock");
    let listener = UnixListener::bind(&barrier).unwrap();
    let log = store.paths().hook_drainer_log();
    let mut child = drain_command(&env)
        .env("RIMZ_TEST_HOOK_DRAIN_TIMING", "1")
        .env("RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY", &barrier)
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "100")
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let mut release = apply_barrier(&store, Some(&mut child), &listener, "apply never paused");
    assert!(timing_records(&std::fs::read(&log).unwrap()).is_empty());
    assert_eq!(ingress::read_cursor(store.paths()).unwrap().applied, 0);
    release.write_all(&[1]).unwrap();
    assert!(child.wait().unwrap().success());
    let records = timing_records(&std::fs::read(log).unwrap());
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["ingress"], frame.event_id.as_str());
    assert_eq!(records[0]["hook_event"], "Stop");
    assert_eq!(records[0]["applied"], true);
    assert!(records[0]["claim_to_applied_us"].as_u64().unwrap() > 0);
}

#[test]
fn timing_marks_a_processor_error_as_unapplied() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut frame = stop_frame(&env);
    frame.payload = "{".into();
    let (frame, _) = append_frame(&env, frame);
    // Prevent a spawned drainer from winning the election so --once drains inline
    // and writes timing records to its own stderr.
    let _spawning =
        WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_spawn_lock()).unwrap();
    let output = drain_command(&env)
        .arg("--once")
        .env("RIMZ_TEST_HOOK_DRAIN_TIMING", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let records = timing_records(&output.stderr);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["ingress"], frame.event_id.as_str());
    assert_eq!(records[0]["applied"], false);
}

#[test]
fn deferred_lifecycle_and_active_time_use_the_ingress_timestamp() {
    let env = Env::new();
    env.record(&env.project_root);
    let started = Timestamp::now() - Duration::from_secs(10);
    let mut prompt = stop_frame(&env);
    prompt.ts = started;
    prompt.event = Some("UserPromptSubmit".into());
    prompt.payload = json!({"session_id": "drain-session", "prompt": "work on this"}).to_string();
    let (prompt, _) = append_frame(&env, prompt);
    let mut stop = stop_frame(&env);
    stop.ts = started + Duration::from_secs(10);
    let (stop, _) = append_frame(&env, stop);
    once(&env);
    for frame in [&prompt, &stop] {
        let events = derived(&env, &frame.event_id);
        assert!(!events.is_empty(), "{events:?}");
        assert!(
            events.iter().all(|event| event.timestamp == frame.ts),
            "all frame events must retain ingress time: {events:?}"
        );
    }
    let store = env.store();
    let records = rimz::store::active_time::read_for_keys(
        store.runtime_paths(),
        [("claude", "drain-session")],
    );
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].last_progress, stop.ts);
    assert_eq!(
        records[0].credited_ms, 10_000,
        "deferred apply must not collapse the working span"
    );
    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents;
    let agent = agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "drain-session")
        .unwrap();
    assert_eq!(agent.turn_started_at, Some(prompt.ts));
    assert_eq!(agent.turn_ended_at, Some(stop.ts));
}

#[test]
fn completed_effort_releases_are_not_repeated_on_replay() {
    let env = Env::new();
    env.record(&env.project_root);
    let started = Timestamp::now() - Duration::from_secs(10);
    let mut prompt = stop_frame(&env);
    prompt.ts = started;
    prompt.event = Some("UserPromptSubmit".into());
    prompt.payload = json!({"session_id": "drain-session", "prompt": "work on this"}).to_string();
    let mut apply = env.rimz();
    apply
        .args(["hooks", "apply"])
        .stdin(std::process::Stdio::piped());
    let output = env
        .spawn_payload(apply, &serde_json::to_string(&prompt).unwrap())
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let mut stop = stop_frame(&env);
    stop.ts = started + Duration::from_secs(10);
    let (stop, _) = append_frame(&env, stop);
    let (mut drainer, release) = paused_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY");
    let directory = env.rimz_home().join("accounts/.history/session-effort");
    let read_effort = || {
        std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|entry| rimz::agents::spending::session_effort::read_segment(&entry.path()))
            .map(|record| serde_json::to_value(record).unwrap())
            .collect::<Vec<_>>()
    };
    let before = read_effort();
    drainer.kill().unwrap();
    drainer.wait().unwrap();
    drop(release);
    once(&env);
    assert_eq!(
        before.len(),
        2,
        "the first apply records one prompt and one active release: {before:?}"
    );
    assert_eq!(before[0]["event"], "from_user");
    assert_eq!(before[1]["event"], "active");
    assert_eq!(before[1]["active_ms"], 10_000);
    assert_eq!(before[1]["at"], stop.ts.to_string());
    assert_eq!(
        read_effort(),
        before,
        "a completed effect is never credited twice"
    );
}

#[test]
fn effort_write_failure_warns_without_changing_the_hook_reply() {
    let env = Env::new();
    env.record(&env.project_root);
    let directory = env.rimz_home().join("accounts/.history");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("session-effort"), "block effort writes").unwrap();
    let started = Timestamp::now() - Duration::from_secs(10);
    for (event, at, payload) in [
        (
            "UserPromptSubmit",
            started,
            json!({"session_id": "drain-session", "prompt": "work on this"}),
        ),
        (
            "Stop",
            started + Duration::from_secs(10),
            json!({"session_id": "drain-session"}),
        ),
    ] {
        let mut frame = stop_frame(&env);
        frame.event = Some(event.into());
        frame.ts = at;
        frame.payload = payload.to_string();
        let mut apply = env.rimz();
        apply
            .args(["hooks", "apply"])
            .env("RUST_LOG", "warn")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let output = env
            .spawn_payload(apply, &serde_json::to_string(&frame).unwrap())
            .wait_with_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(
            output.stdout.is_empty(),
            "the provider's reply remains neutral: {output:?}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("failed to append session effort"),
            "{event}: {stderr}"
        );
    }
    let store = env.store();
    let records = rimz::store::active_time::read_for_keys(
        store.runtime_paths(),
        [("claude", "drain-session")],
    );
    assert_eq!(records[0].credited_ms, 10_000);
    assert!(!records[0].active);
    let entries = rimz::transcript::read_all(store.paths()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].entry, rimz::transcript::TranscriptKind::Prompt);
}

// A hang guard: cargo xtask stress has no per-copy timeout, a failed apply child can leave its
// watched drainer alive, and a drainer the hook or reload spawned has no handle to watch.
const READINESS_HANG_GUARD: Duration = Duration::from_secs(60);

/// Polls `probe` until it is ready. `child` is the process whose exit makes readiness
/// impossible, and its piped stderr joins the exit panic; `None` when the test holds no handle
/// to it, bounded by the hang guard alone.
#[track_caller]
fn wait_for_readiness<T>(
    store: &rimz::Store,
    mut child: Option<&mut std::process::Child>,
    boundary: &str,
    mut probe: impl FnMut() -> Option<T>,
) -> T {
    let started = Instant::now();
    loop {
        if let Some(ready) = probe() {
            return ready;
        }
        if let Some(status) = child.as_mut().and_then(|child| child.try_wait().unwrap()) {
            if let Some(ready) = probe() {
                return ready;
            }
            let stderr = child
                .and_then(|child| child.stderr.take())
                .map(|pipe| format!("; stderr: {:?}", std::io::read_to_string(pipe)))
                .unwrap_or_default();
            panic!(
                "{boundary}: process exited with {status}{stderr}; log: {:?}",
                std::fs::read_to_string(store.paths().hook_drainer_log())
            );
        }
        assert!(
            started.elapsed() < READINESS_HANG_GUARD,
            "{boundary}: not ready after {READINESS_HANG_GUARD:?}; log: {:?}",
            std::fs::read_to_string(store.paths().hook_drainer_log())
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[track_caller]
fn apply_barrier(
    store: &rimz::Store,
    child: Option<&mut std::process::Child>,
    listener: &std::os::unix::net::UnixListener,
    boundary: &str,
) -> std::os::unix::net::UnixStream {
    listener.set_nonblocking(true).unwrap();
    wait_for_readiness(store, child, boundary, || match listener.accept() {
        Ok((stream, _)) => Some(stream),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => None,
        Err(error) => panic!(
            "{boundary}: {error}; log: {:?}",
            std::fs::read_to_string(store.paths().hook_drainer_log())
        ),
    })
}

/// Connects once the drainer's listener is bound; proves neither an accept nor its ownership guard.
#[track_caller]
fn drainer_connection(
    store: &rimz::Store,
    child: Option<&mut std::process::Child>,
) -> std::os::unix::net::UnixStream {
    wait_for_readiness(store, child, "drainer did not bind", || {
        std::os::unix::net::UnixStream::connect(store.runtime_paths().hook_drainer_socket_path())
            .ok()
    })
}

#[test]
fn prompt_receipt_does_not_wait_for_a_later_frame() {
    use std::io::{BufRead as _, BufReader};
    use std::os::unix::net::{UnixListener, UnixStream};

    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.record(&env.project_root);
    let store = env.store();
    let first_socket = store.runtime_paths().sock_dir.join("first-apply.sock");
    let later_socket = store.runtime_paths().sock_dir.join("later-apply.sock");
    let first_barrier = UnixListener::bind(&first_socket).unwrap();
    let _later_barrier = UnixListener::bind(&later_socket).unwrap();
    let seat = rimz::testkit::agent_state("claude", "drain-session", Timestamp::now());
    let notice = rimz::store::message::MessageRecord::new(
        env.workspace_id.clone(),
        &seat,
        "Review is yours.".into(),
        rimz::store::message::DeliveryGate::Done,
    )
    .with_sender(rimz::store::message::MessageSender::Harness {
        notice: rimz::store::message::HarnessNotice::Stage,
    });
    store.queue_message(&notice, "drain-test").unwrap();
    store
        .record_sent_batch(std::slice::from_ref(&notice), "drain-test")
        .unwrap();
    let mut prompt = stop_frame(&env);
    prompt.event = Some("UserPromptSubmit".into());
    prompt.payload = json!({
        "session_id": "drain-session",
        "prompt": "Type: STAGE\nFrom: @rimz\nContent:\nReview is yours."
    })
    .to_string();
    prompt.env.insert("RIMZ_RUNTIME_ENV".into(), "1".into());
    prompt.env.insert(
        "RIMZ_TEST_HOOK_APPLY".into(),
        first_socket.display().to_string(),
    );
    let (prompt, through) = append_frame(&env, prompt);
    let mut later = stop_frame(&env);
    later.env.insert(
        "RIMZ_TEST_HOOK_APPLY".into(),
        later_socket.display().to_string(),
    );
    append_frame(&env, later);
    let mut drainer = drain_command(&env).spawn().unwrap();
    let mut release = apply_barrier(
        &store,
        Some(&mut drainer),
        &first_barrier,
        "apply never reached its barrier",
    );
    let mut request =
        UnixStream::connect(store.runtime_paths().hook_drainer_socket_path()).unwrap();
    // The apply includes the git enrichment, budgeted 1 s; stay below the
    // later barrier's 10 s release timeout so that frame is blocked throughout.
    request
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    writeln!(
        request,
        "{}",
        json!({"through": through, "reply_for": prompt.event_id})
    )
    .unwrap();
    release.write_all(&[1]).unwrap();
    let mut line = String::new();
    let received = BufReader::new(request).read_line(&mut line);
    drainer.kill().unwrap();
    drainer.wait().unwrap();
    assert!(
        matches!(received, Ok(read) if read > 0),
        "an applied prompt must be answered while the later frame is blocked: {received:?}"
    );
    let receipt: Value = serde_json::from_str(&line).unwrap();
    assert!(receipt["applied"].as_u64().unwrap() >= through);
    assert!(
        receipt["reply"]["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|context| context.contains("$ git status --short --branch")),
        "the receipt must carry the prompt's git-enriched reply: {receipt}"
    );
}

#[test]
fn stop_answers_a_satisfied_reply_client() {
    use std::io::{BufRead as _, BufReader};

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut frame = stop_frame(&env);
    frame.source = AgentKind::new_unchecked("antigravity");
    frame.event = Some("PreInvocation".into());
    frame.payload = json!({"conversationId": "antigravity-stop", "invocationNum": 0}).to_string();
    let (frame, through) = append_frame(&env, frame);
    let (mut drainer, mut release) = paused_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY");
    let mut request = drainer_connection(&store, Some(&mut drainer));
    request
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    writeln!(
        request,
        "{}",
        json!({"through":through, "reply_for":frame.event_id})
    )
    .unwrap();
    let mut stop = drainer_connection(&store, Some(&mut drainer));
    writeln!(stop, "{}", json!({"through":0, "stop":true})).unwrap();
    release.write_all(&[1]).unwrap();
    let mut line = String::new();
    let received = BufReader::new(request).read_line(&mut line);
    assert!(drainer.wait().unwrap().success());
    assert!(
        WorkspaceLock::try_acquire(&store.runtime_paths().hook_drainer_lock())
            .unwrap()
            .is_some()
    );
    assert!(
        received.is_ok() && !line.is_empty(),
        "a stop must answer the satisfied client: {received:?}"
    );
    let receipt: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        receipt["reply"],
        json!({}),
        "the earned reply must survive stop"
    );
    assert!(receipt["applied"].as_u64().unwrap() >= through);
}

#[test]
fn late_request_claims_a_cached_reply_once() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut frame = stop_frame(&env);
    frame.source = AgentKind::new_unchecked("antigravity");
    frame.event = Some("PreInvocation".into());
    frame.payload = json!({"conversationId": "antigravity-late", "invocationNum": 0}).to_string();
    let (frame, through) = append_frame(&env, frame);
    let mut drainer = drain_command(&env).spawn().unwrap();
    let _lease = drainer_connection(&store, Some(&mut drainer));
    rimz::hook_drain::drain_through(&store, through, None, Duration::from_secs(5)).unwrap();
    let receipt = rimz::hook_drain::drain_through(
        &store,
        through,
        Some(frame.event_id.clone()),
        Duration::from_secs(2),
    )
    .unwrap();
    let second = rimz::hook_drain::drain_through(
        &store,
        through,
        Some(frame.event_id),
        Duration::from_secs(2),
    )
    .unwrap();
    drainer.kill().unwrap();
    drainer.wait().unwrap();
    assert_eq!(
        receipt.reply,
        Some(json!({})),
        "a request arriving after apply must still get its computed decision"
    );
    assert_eq!(second.reply, None, "a reply is claimed only once");
}

#[test]
fn truncated_ingress_receipts_do_not_reuse_the_old_offset() {
    use std::io::{BufRead as _, BufReader};
    use std::os::unix::net::UnixStream;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let (_, through) = append_stop(&env);
    let mut drainer = drain_command(&env).spawn().unwrap();
    let _lease = drainer_connection(&store, Some(&mut drainer));
    let old =
        rimz::hook_drain::drain_through(&store, through, None, Duration::from_secs(5)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while std::fs::metadata(&store.paths().hook_ingress_log)
        .unwrap()
        .len()
        != 0
    {
        assert!(
            Instant::now() < deadline,
            "drainer never truncated its completed log"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut request =
        UnixStream::connect(store.runtime_paths().hook_drainer_socket_path()).unwrap();
    request
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    writeln!(request, "{}", json!({"through": 0, "reply_for": null})).unwrap();
    let mut line = String::new();
    BufReader::new(request).read_line(&mut line).unwrap();
    drainer.kill().unwrap();
    drainer.wait().unwrap();
    let empty: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        empty["applied"], 0,
        "a new ingress epoch has applied zero bytes"
    );
    assert_ne!(
        empty["epoch"],
        serde_json::to_value(old).unwrap()["epoch"],
        "offset reuse must be distinguishable on the wire"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn apply_child_preserves_the_process_coverage_profile_path() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let socket = store.runtime_paths().sock_dir.join("profile-apply.sock");
    let barrier = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let mut frame = stop_frame(&env);
    frame
        .env
        .insert("RIMZ_TEST_HOOK_APPLY".into(), socket.display().to_string());
    frame.env.remove("LLVM_PROFILE_FILE");
    append_frame(&env, frame);
    let mut hook = env.hook_command("claude");
    hook.env("RIMZ_BIN", env.project_root.join("missing-rimz"))
        .env("LLVM_PROFILE_FILE", "/dev/null");
    let mut child = env.spawn_payload(
        hook,
        &json!({"hook_event_name": "Stop", "session_id": "profile-stop"}).to_string(),
    );
    let mut release = apply_barrier(
        &store,
        Some(&mut child),
        &barrier,
        "apply never reached its barrier",
    );
    let pid = nix::sys::socket::getsockopt(&release, nix::sys::socket::sockopt::PeerCredentials)
        .unwrap()
        .pid();
    let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap();
    release.write_all(&[1]).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        environ
            .split(|byte| *byte == 0)
            .any(|entry| entry == b"LLVM_PROFILE_FILE=/dev/null"),
        "apply must inherit the process's profile path even when the ingress frame lacks it"
    );
}

#[test]
fn inline_drain_finishes_a_started_frame_after_the_reply_deadline() {
    use std::os::unix::net::UnixListener;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let socket = store.runtime_paths().sock_dir.join("inline-apply.sock");
    let barrier = UnixListener::bind(&socket).unwrap();
    let mut frame = stop_frame(&env);
    frame
        .env
        .insert("RIMZ_TEST_HOOK_APPLY".into(), socket.display().to_string());
    let (started, started_end) = append_frame(&env, frame);
    let (pending, _) = append_stop(&env);
    let mut hook = env.hook_command("claude");
    hook.env("RIMZ_BIN", env.project_root.join("missing-rimz"));
    let mut child = env.spawn_payload(
        hook,
        &json!({"hook_event_name": "Stop", "session_id": "deadline-stop"}).to_string(),
    );
    let mut release = apply_barrier(
        &store,
        Some(&mut child),
        &barrier,
        "apply never reached its barrier",
    );
    std::thread::sleep(Duration::from_millis(1300));
    let _ = release.write_all(&[1]);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        derived(&env, &started.event_id).len(),
        1,
        "the reply deadline must not kill and consume a started frame"
    );
    let cursor = ingress::read_cursor(store.paths()).unwrap();
    assert_eq!(cursor.applied, started_end);
    assert_eq!(cursor.claimed, started_end);
    let (frames, _) = ingress::read_from_offset(store.paths(), started_end).unwrap();
    assert_eq!(frames.len(), 2, "later frames must remain pending");
    for (frame, _) in &frames {
        assert!(derived(&env, &frame.event_id).is_empty());
    }
    assert_eq!(frames[0].0.event_id, pending.event_id);
    let diagnostics = std::fs::read_to_string(diag_log_path(&env)).unwrap_or_default();
    assert!(!diagnostics.contains("hook_apply_failed"), "{diagnostics}");
    once(&env);
    for (frame, _) in frames {
        assert_eq!(derived(&env, &frame.event_id).len(), 1);
    }
}

#[test]
fn inline_drain_stops_at_the_hook_reply_deadline() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let (frame, _) = append_stop(&env);
    let workspace = WorkspaceLock::acquire(&store.paths().workspace_lock).unwrap();
    let mut hook = env.hook_command("claude");
    hook.env("RIMZ_BIN", env.project_root.join("missing-rimz"));
    let mut child = env.spawn_payload(
        hook,
        &json!({"hook_event_name": "Stop", "session_id": "deadline-stop"}).to_string(),
    );
    let hook_pid = child.id();
    // Caps the run well under the 30 s `LOCK_WAIT` a drain ignoring its
    // deadline would spend on the held workspace.lock.
    let cap = Instant::now() + Duration::from_secs(15);
    let exited_at = loop {
        if child.try_wait().unwrap().is_some() {
            break Some(Timestamp::now());
        }
        if Instant::now() >= cap {
            break None;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if exited_at.is_none() {
        child.kill().unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        exited_at.is_some(),
        "an inline drain must not wait past the hook deadline to start a frame"
    );
    assert!(output.status.success(), "{output:?}");
    drop(workspace);
    let (frames, _) = ingress::read_from_offset(store.paths(), 0).unwrap();
    let hook_frame = frames
        .iter()
        .map(|(frame, _)| frame)
        .find(|frame| frame.hook_pid == hook_pid)
        .expect("the hook appends its own frame");
    // Clocked from the hook's frame stamp, taken after exec and startup, so a
    // slow start under load does not count. The bound covers `REPLY_WAIT`
    // (1,200 ms) plus slack for the append, the failed drainer spawns, exit,
    // and the poll interval.
    let drained_in = exited_at.unwrap().duration_since(hook_frame.ts);
    assert!(
        drained_in <= jiff::SignedDuration::from_millis(2500),
        "an inline drain must not wait past the hook deadline to start a frame: \
         {drained_in:#} from the hook's frame stamp to its exit"
    );
    assert!(derived(&env, &frame.event_id).is_empty());
    assert_eq!(
        ingress::read_cursor(store.paths()).unwrap(),
        HookDrainCursor::default(),
        "a frame reached with no time left must not be claimed"
    );
    assert_eq!(frames.len(), 2, "both frames must remain pending");
}

#[test]
#[cfg(target_os = "linux")]
fn hook_append_completes_while_another_process_holds_workspace_lock() {
    use std::io::{BufRead as _, BufReader};

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let _spawning =
        WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_spawn_lock()).unwrap();
    let mut holder = Command::new("flock")
        .arg(&store.paths().workspace_lock)
        .args(["/bin/sh", "-c", "printf 'locked\\n'; read release"])
        .env_clear()
        .env("HOME", &env.home_root)
        .env("XDG_RUNTIME_DIR", &env.runtime_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(holder.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready, "locked\n");
    let mut hook = env.hook_command("codex");
    hook.env("RIMZ_WORKSPACE_ID", env.workspace_id.as_str())
        .env("RIMZ_PROJECT_ROOT", &env.project_root);
    let mut child = env.spawn_payload(hook, &json!({"hook_event_name": "Stop", "session_id": "unblocked-stop", "last_assistant_message": "done"}).to_string());
    // Sized for a cold hook exec under parallel load. The holder keeps
    // workspace.lock until after this deadline, so a hook that waited on it
    // would still miss the deadline.
    let deadline = Instant::now() + Duration::from_secs(15);
    let completed = loop {
        if child.try_wait().unwrap().is_some() {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    drop(holder.stdin.take());
    holder.wait().unwrap();
    if !completed {
        child.kill().unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(completed, "a hook append must not wait on workspace.lock");
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        ingress::read_from_offset(store.paths(), 0).unwrap().0.len(),
        1
    );
    assert!(env.read_events().is_empty());
}

#[test]
fn queued_codex_stops_decode_each_captured_provider_home() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut frames = Vec::new();
    for (session, errored) in [("failed-session", true), ("success-session", false)] {
        let home = env.project_root.join(session);
        let sessions = home.join("sessions");
        let day = sessions.join("2026/06/11");
        std::fs::create_dir_all(&day).unwrap();
        let tail = if errored {
            json!({"timestamp": "2026-06-11T07:18:00.000Z", "type": "event_msg", "payload": {"type": "turn_error", "message": "You've hit your usage limit", "codexErrorInfo": "usageLimitExceeded"}})
        } else {
            json!({"timestamp": "2026-06-11T07:18:00.000Z", "type": "event_msg", "payload": {"type": "task_complete", "last_agent_message": "finished"}})
        };
        std::fs::write(
            day.join(format!("rollout-2026-06-11T07-18-00-{session}.jsonl")),
            format!("{tail}\n"),
        )
        .unwrap();
        let mut frame = stop_frame(&env);
        frame.source = AgentKind::new_unchecked("codex");
        frame.payload = json!({"session_id": session}).to_string();
        frame
            .env
            .insert("CODEX_HOME".into(), home.display().to_string());
        frames.push((append_frame(&env, frame).0.event_id, errored));
    }
    once(&env);
    for (id, expected_error) in frames {
        let observed_error = derived(&env, &id)
            .into_iter()
            .find_map(|event| match event.kind() {
                EventKind::AgentLifecycle(payload) => match payload.observation.signal {
                    LifecycleSignal::TurnEnded { errored, .. } => Some(errored),
                    _ => None,
                },
                _ => None,
            });
        assert_eq!(
            observed_error,
            Some(expected_error),
            "decode must use this frame's provider home"
        );
    }
}

/// Each apply attempt's deadline. It also times a healthy child's process start, which gate load
/// has stretched past 3 s, and a stopped child holds the drainer this long before its kill.
const APPLY_TIMEOUT_MS: &str = "10000";

fn drain_command(env: &Env) -> Command {
    let mut command = env.rimz();
    command
        .args(["hooks", "drain", "--project-root"])
        .arg(&env.project_root);
    command
}

fn once(env: &Env) {
    let output = drain_command(env)
        .arg("--once")
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "1000")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
}

fn derived(env: &Env, id: &EventId) -> Vec<rimz::EventEnvelope> {
    env.read_events()
        .into_iter()
        .filter(|event| event.ingress.as_ref() == Some(id))
        .collect()
}

fn late_drainer_client(
    listener: &std::os::unix::net::UnixListener,
    deadline: Instant,
) -> Option<std::os::unix::net::UnixStream> {
    listener.set_nonblocking(true).unwrap();
    while Instant::now() < deadline {
        match listener.accept() {
            Ok((stream, _)) => return Some(stream),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("accept late drainer client: {error}"),
        }
    }
    None
}

#[test]
fn once_is_served_by_a_drainer_that_binds_after_the_connect_window() {
    use std::io::{BufRead as _, BufReader};

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    append_stop(&env);
    let _lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let started = Instant::now();
    let mut child = drain_command(&env)
        .arg("--once")
        .env("RIMZ_BIN", "/bin/true")
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let listener =
        std::os::unix::net::UnixListener::bind(store.runtime_paths().hook_drainer_socket_path())
            .unwrap();
    let client = late_drainer_client(&listener, started + Duration::from_secs(5));
    if let Some(mut client) = client {
        client
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut line = String::new();
        BufReader::new(&client).read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["stop"], false);
        writeln!(client, "{}", json!({"applied":1,"epoch":null,"reply":null})).unwrap();
    } else {
        child.kill().unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "late socket was not served within 5 s: {output:?}"
    );
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
}

#[test]
fn once_drains_inline_when_a_lock_holder_without_a_socket_releases() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let (frame, _) = append_stop(&env);
    let lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let _spawning =
        WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_spawn_lock()).unwrap();
    let started = Instant::now();
    let child = drain_command(&env).arg("--once").spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    drop(lifetime);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
    let events = derived(&env, &frame.event_id);
    assert!(
        events
            .iter()
            .any(|event| matches!(event.kind(), EventKind::AgentLifecycle(_))),
        "{events:?}"
    );
}

#[test]
fn once_fails_with_the_unanswered_error_at_its_deadline() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    append_stop(&env);
    let _lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let started = Instant::now();
    let output = drain_command(&env)
        .arg("--once")
        .env("RIMZ_BIN", "/bin/true")
        .env("RIMZ_TEST_HOOK_DRAIN_ONCE_WAIT_MS", "1000")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("hook drainer did not answer within"),
        "{stderr}"
    );
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn once_names_a_drainer_that_accepted_without_a_receipt() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    append_stop(&env);
    let _lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let _silent =
        std::os::unix::net::UnixListener::bind(store.runtime_paths().hook_drainer_socket_path())
            .unwrap();
    let output = drain_command(&env)
        .arg("--once")
        .env("RIMZ_TEST_HOOK_DRAIN_ONCE_WAIT_MS", "1000")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("hook drainer accepted the request but sent no receipt within"),
        "{stderr}"
    );
    assert!(!stderr.contains("fuser"), "{stderr}");
}

#[test]
fn stop_drainer_sends_stop_to_a_drainer_that_binds_late() {
    use std::io::{BufRead as _, BufReader};

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let started = Instant::now();
    let child = env
        .rimz()
        .args(["reset", "--yes", "--no-start"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let listener =
        std::os::unix::net::UnixListener::bind(store.runtime_paths().hook_drainer_socket_path())
            .unwrap();
    let client = late_drainer_client(&listener, started + Duration::from_secs(5));
    let mut line = String::new();
    if let Some(client) = client {
        client
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        BufReader::new(client).read_line(&mut line).unwrap();
    }
    drop(lifetime);
    let output = child.wait_with_output().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "late drainer did not receive stop within 5 s: {output:?}"
    );
    let request: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(request["stop"], true);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn drainer_lease_waits_for_a_late_socket() {
    use std::io::{BufRead as _, BufReader};
    use std::os::unix::net::UnixListener;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let _lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let _spawning =
        WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_spawn_lock()).unwrap();
    let socket = store.runtime_paths().hook_drainer_socket_path();
    let binder = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        let listener = UnixListener::bind(socket).unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut line = String::new();
        let received = BufReader::new(&stream).read_line(&mut line);
        let request = serde_json::from_str::<Value>(&line).unwrap_or_default();
        if request["lease"] == true {
            writeln!(stream, "{}", json!({"applied":0,"epoch":null,"reply":null})).unwrap();
        }
        (listener, stream, received, request)
    });
    let started = Instant::now();
    let lease = rimz::hook_drain::DrainerLease::acquire(&store, Duration::from_secs(5));
    let (_listener, _stream, received, request) = binder.join().unwrap();
    assert_eq!(
        request["lease"], true,
        "the lease must request an answer: {received:?}; {request}"
    );
    assert_eq!(request["through"], 0);
    assert!(request["reply_for"].is_null());
    assert!(
        lease.is_ok(),
        "lease did not wait for a late socket: {:?}",
        lease.err()
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    lease.unwrap().refresh().unwrap();
}

#[test]
fn drainer_lease_requires_an_answer_before_its_deadline() {
    use std::os::unix::net::UnixListener;

    let mut unanswered = Vec::new();
    for accept in [true, false] {
        let env = Env::new();
        env.record(&env.project_root);
        let store = env.store();
        let _spawning =
            WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_spawn_lock()).unwrap();
        let listener =
            UnixListener::bind(store.runtime_paths().hook_drainer_socket_path()).unwrap();
        let server = accept.then(|| {
            let listener = listener.try_clone().unwrap();
            std::thread::spawn(move || listener.accept().unwrap())
        });
        let started = Instant::now();
        let lease = rimz::hook_drain::DrainerLease::acquire(&store, Duration::from_millis(200));
        let _connection = server.map(|server| server.join().unwrap());
        let failed = matches!(lease, Err(rimz::hook_drain::HookDrainErr::NoReceipt { .. }));
        unanswered.push((accept, failed, started.elapsed()));
    }
    assert!(
        unanswered.iter().all(|(_, failed, _)| *failed),
        "an unserved socket must never grant a lease: {unanswered:?}"
    );
    assert!(
        unanswered
            .iter()
            .all(|(_, _, elapsed)| *elapsed < Duration::from_secs(2)),
        "the acquisition deadline must bound the answer wait: {unanswered:?}"
    );
}

fn pin_drainer_spawn(env: &Env) {
    let command = env.rimz();
    let mut argv = vec!["/usr/bin/env".to_owned()];
    for (name, _) in command.get_envs().filter(|(_, value)| value.is_none()) {
        argv.extend(["-u".to_owned(), name.to_str().unwrap().to_owned()]);
    }
    argv.extend(command.get_envs().filter_map(|(name, value)| {
        value.map(|value| format!("{}={}", name.to_str().unwrap(), value.to_str().unwrap()))
    }));
    argv.push(command.get_program().to_str().unwrap().to_owned());
    let binary = crate::common::write_path_shim(
        &env.home_root.join("drainer-bin"),
        "rimz",
        &format!(
            "exec {} \"$@\"",
            shlex::try_join(argv.iter().map(String::as_str)).unwrap()
        ),
    );
    env.store()
        .record_room_bin(
            &env.resolve_workspace(&env.project_root),
            binary,
            "lease-test".to_owned(),
        )
        .unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn drainer_lease_rejects_an_exiting_drainers_backlog() {
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    let env = Env::new();
    env.record(&env.project_root);
    pin_drainer_spawn(&env);
    let store = env.store();
    let barrier = store.runtime_paths().sock_dir.join("idle-exit.sock");
    let listener = UnixListener::bind(&barrier).unwrap();
    let mut drainer = drain_command(&env)
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "50")
        .env("RIMZ_TEST_HOOK_DRAIN_BEFORE_UNLINK", &barrier)
        .spawn()
        .unwrap();
    let mut release = apply_barrier(
        &store,
        Some(&mut drainer),
        &listener,
        "drainer never decided to idle out",
    );
    let (answers, received) = mpsc::channel();
    let acquiring = store.clone();
    let worker = std::thread::spawn(move || {
        answers
            .send(rimz::hook_drain::DrainerLease::acquire(
                &acquiring,
                Duration::from_secs(30),
            ))
            .unwrap();
    });
    let early = received.recv_timeout(Duration::from_millis(200));
    release.write_all(&[1]).unwrap();
    assert!(drainer.wait().unwrap().success());
    let answered_early = early.is_ok();
    let lease = early.unwrap_or_else(|_| received.recv_timeout(Duration::from_secs(30)).unwrap());
    worker.join().unwrap();
    assert!(
        !answered_early,
        "a backlog connection is not an answered lease from a live drainer"
    );
    let _lease = lease.unwrap();
    let connection = drainer_connection(&store, None);
    let pid = nix::sys::socket::getsockopt(&connection, nix::sys::socket::sockopt::PeerCredentials)
        .unwrap()
        .pid();
    assert_ne!(
        pid as u32,
        drainer.id(),
        "a successor must answer the lease"
    );
    assert_eq!(
        rimz::proc::process_liveness(pid as u32, None),
        rimz::proc::ProcessLiveness::Live
    );
}

#[test]
fn drainer_lease_respawns_after_the_spawn_lock_is_released() {
    use std::sync::mpsc;

    let env = Env::new();
    env.record(&env.project_root);
    pin_drainer_spawn(&env);
    let store = env.store();
    let spawning =
        WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_spawn_lock()).unwrap();
    let (started, running) = mpsc::channel();
    let acquiring = store.clone();
    let worker = std::thread::spawn(move || {
        started.send(()).unwrap();
        rimz::hook_drain::DrainerLease::acquire(&acquiring, Duration::from_secs(5))
    });
    running.recv().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    drop(spawning);
    let lease = worker.join().unwrap();
    assert!(
        lease.is_ok(),
        "acquire must spawn again after contention: {:?}",
        lease.err()
    );
    let _connection = drainer_connection(&store, None);
    assert!(
        WorkspaceLock::try_acquire(&store.runtime_paths().hook_drainer_lock())
            .unwrap()
            .is_none()
    );
}

fn paused_drainer(
    env: &Env,
    failpoint: &str,
) -> (std::process::Child, std::os::unix::net::UnixStream) {
    let barrier = env.store().runtime_paths().sock_dir.join("drain-test.sock");
    let listener = std::os::unix::net::UnixListener::bind(&barrier).unwrap();
    let mut child = drain_command(env).env(failpoint, &barrier).spawn().unwrap();
    let stream = apply_barrier(
        &env.store(),
        Some(&mut child),
        &listener,
        "drainer did not reach the crash boundary",
    );
    (child, stream)
}

#[test]
fn hung_apply_is_killed_and_the_next_frame_is_applied() {
    use std::io::{BufRead as _, BufReader, Read as _};
    use std::os::unix::net::{UnixListener, UnixStream};

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let barrier = store.runtime_paths().sock_dir.join("hung-apply.sock");
    let listener = UnixListener::bind(&barrier).unwrap();
    let mut frame = stop_frame(&env);
    frame
        .env
        .insert("RIMZ_TEST_HOOK_APPLY".into(), barrier.display().to_string());
    let (hung, _) = append_frame(&env, frame);
    let (next, through) = append_stop(&env);
    let mut drainer = drain_command(&env)
        .env("RIMZ_TEST_HOOK_APPLY_TIMEOUT_MS", APPLY_TIMEOUT_MS)
        .stderr(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(store.paths().hook_drainer_log())
                .unwrap(),
        )
        .spawn()
        .unwrap();
    let mut blocked = apply_barrier(&store, Some(&mut drainer), &listener, "apply did not hang");
    let children = rimz::proc::children(drainer.id());
    assert_eq!(children.len(), 1, "{children:?}");
    let child_pid = children[0];
    // Stopped, the held child never reaches the rendezvous's own 10 s panic: only the kill ends it.
    signal(child_pid, nix::sys::signal::Signal::SIGSTOP);
    let mut request =
        UnixStream::connect(store.runtime_paths().hook_drainer_socket_path()).unwrap();
    // The hung frame's apply window, then the next frame's own window for its new child.
    request
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    writeln!(
        request,
        "{}",
        json!({"through": through, "reply_for": null})
    )
    .unwrap();
    let mut reply = String::new();
    let received = BufReader::new(request).read_line(&mut reply);
    drainer.kill().unwrap();
    drainer.wait().unwrap();
    assert!(
        received.is_ok(),
        "a hung apply must not block the next frame: {received:?}"
    );
    let receipt: Value = serde_json::from_str(&reply).unwrap();
    assert!(receipt["applied"].as_u64().unwrap() >= through);
    blocked
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    assert_eq!(
        blocked.read(&mut [0]).unwrap(),
        0,
        "hung child must close its socket"
    );
    assert_eq!(
        rimz::proc::process_liveness(child_pid, None),
        rimz::proc::ProcessLiveness::Dead,
        "hung child must be reaped"
    );
    let log = std::fs::read_to_string(store.paths().hook_drainer_log()).unwrap();
    assert!(
        log.contains("hook ingress apply failed") && log.contains("timed out"),
        "{log}"
    );
    assert!(derived(&env, &hung.event_id).is_empty());
    assert_eq!(derived(&env, &next.event_id).len(), 1);
    assert_eq!(
        ingress::read_cursor(store.paths()).unwrap(),
        HookDrainCursor {
            applied_frames: Some(0),
            ..HookDrainCursor::default()
        }
    );
    assert_eq!(
        std::fs::metadata(&store.paths().hook_ingress_log)
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn leased_idle_drainer_blocks_without_progress_wakeups() {
    use std::io::{BufRead as _, BufReader, Read as _};
    use std::os::unix::net::{UnixListener, UnixStream};

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let counter = store.runtime_paths().sock_dir.join("drain-ticks.sock");
    let listener = UnixListener::bind(&counter).unwrap();
    let mut drainer = drain_command(&env)
        .env("RIMZ_TEST_HOOK_DRAIN_TICKS", &counter)
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "50")
        .spawn()
        .unwrap();
    let (mut ticks, _) = listener.accept().unwrap();
    let lease = UnixStream::connect(store.runtime_paths().hook_drainer_socket_path()).unwrap();
    let mut request =
        UnixStream::connect(store.runtime_paths().hook_drainer_socket_path()).unwrap();
    writeln!(request, "{}", json!({"through": 0, "reply_for": null})).unwrap();
    request
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    ticks.write_all(&[1]).unwrap();
    let mut reply = String::new();
    BufReader::new(request).read_line(&mut reply).unwrap();
    ticks.set_nonblocking(true).unwrap();
    while ticks.read(&mut [0; 1024]).is_ok_and(|count| count > 0) {}
    ticks.set_nonblocking(false).unwrap();
    ticks
        .set_read_timeout(Some(Duration::from_millis(150)))
        .unwrap();
    // One iteration can still enter its wait after the receipt reaches us.
    let mut wakeups = 0;
    while ticks.read(&mut [0]).is_ok_and(|count| count > 0) {
        wakeups += 1;
        if wakeups > 1 {
            break;
        }
    }
    let alive = drainer.try_wait().unwrap().is_none();
    drop(lease);
    drainer.kill().unwrap();
    drainer.wait().unwrap();
    assert!(alive, "the lease must keep the idle drainer alive");
    assert!(
        wakeups <= 1,
        "a leased idle drainer must block, not repoll: {wakeups} wakeups"
    );
}

/// Waits up to 5 s for `drainer` to exit on its own, killing it otherwise.
/// The window stays far below the 60 s `DRAINER_IDLE`, so a drainer that
/// ignores its stop condition still fails the caller's assertion.
fn drainer_stops(drainer: &mut std::process::Child) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while drainer.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let stopped = drainer.try_wait().unwrap().is_some();
    if !stopped {
        drainer.kill().unwrap();
        drainer.wait().unwrap();
    }
    stopped
}

#[test]
fn reset_stops_a_leased_drainer_and_allows_a_successor() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut drainer = drain_command(&env).spawn().unwrap();
    let _lease = drainer_connection(&store, Some(&mut drainer));
    store.reset_records(true).unwrap();
    let stopped = drainer_stops(&mut drainer);
    assert!(
        stopped,
        "reset must stop even a leased drainer before clearing ingress"
    );
    let mut hook = env.hook_command("claude");
    hook.args(["--event", "Stop"])
        .env("RIMZ_WORKSPACE_ID", env.workspace_id.as_str())
        .env("RIMZ_PROJECT_ROOT", &env.project_root);
    let output = env
        .spawn_payload(hook, &stop_frame(&env).payload)
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let _successor =
        rimz::hook_drain::DrainerLease::acquire(&store, Duration::from_secs(30)).unwrap();
    let (frame, through) = append_stop(&env);
    rimz::hook_drain::drain_through(&store, through, None, Duration::from_secs(5)).unwrap();
    assert!(!derived(&env, &frame.event_id).is_empty());
}

#[test]
fn drainer_exits_without_unlinking_a_replacement_socket() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let barrier_path = store.runtime_paths().sock_dir.join("drain-test.sock");
    let barrier = std::os::unix::net::UnixListener::bind(&barrier_path).unwrap();
    let mut drainer = drain_command(&env)
        .env("RIMZ_TEST_HOOK_DRAIN_BEFORE_POLL_CLIENTS", &barrier_path)
        .spawn()
        .unwrap();
    let mut release = apply_barrier(
        &store,
        Some(&mut drainer),
        &barrier,
        "drainer did not reach its serve loop",
    );
    let socket = store.runtime_paths().hook_drainer_socket_path();
    let lease = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    std::fs::remove_file(&socket).unwrap();
    let _replacement = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    drop(lease);
    release.write_all(&[1]).unwrap();
    let stopped = drainer_stops(&mut drainer);
    assert!(
        stopped,
        "a lost listener must stop the drainer despite its lease"
    );
    assert!(
        socket.exists(),
        "the old owner must not unlink a replacement listener"
    );
}

#[test]
fn drainer_discards_buffered_frames_after_its_cursor_is_reset() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    append_stop(&env);
    let (stale, _) = append_stop(&env);
    let (mut drainer, mut release) = paused_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY");
    {
        let _workspace = WorkspaceLock::acquire(&store.paths().workspace_lock).unwrap();
        let _ingress = WorkspaceLock::acquire(&store.paths().hook_ingress_lock).unwrap();
        std::fs::remove_file(&store.paths().hook_ingress_log).unwrap();
        std::fs::remove_file(&store.paths().hook_drain_cursor).unwrap();
    }
    let (fresh, _) = append_stop(&env);
    release.write_all(&[1]).unwrap();
    let stopped = drainer_stops(&mut drainer);
    assert!(
        derived(&env, &stale.event_id).is_empty(),
        "buffered pre-reset work must not be applied"
    );
    assert!(stopped, "a cursor mismatch must stop its owner");
    once(&env);
    assert!(!derived(&env, &fresh.event_id).is_empty());
}

#[test]
fn crash_redo_records_the_keyed_native_answer() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut ask = stop_frame(&env);
    ask.event = Some("PreToolUse".into());
    ask.payload = json!({
        "hook_event_name": "PreToolUse", "session_id": "native-replay", "tool_name": "AskUserQuestion", "tool_use_id": "ask-call",
        "tool_input": {"questions": [{"question": "Choose?", "options": [{"label": "safe"}]}]}
    }).to_string();
    let mut apply = env.rimz();
    apply
        .args(["hooks", "apply"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = env
        .spawn_payload(apply, &serde_json::to_string(&ask).unwrap())
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let mut frame = stop_frame(&env);
    frame.event = Some("PostToolUse".into());
    frame.payload = json!({"session_id": "native-replay", "tool_name": "AskUserQuestion", "tool_use_id": "ask-call", "tool_response": {"answers": {"Choose?": "safe"}, "questions": [{"question": "Choose?", "options": [{"label": "safe"}]}]}}).to_string();
    append_frame(&env, frame);
    kill_apply_after_locked_phase(&env);
    once(&env);
    let entries = rimz::transcript::read_all(env.store().paths()).unwrap();
    let answers: Vec<_> = entries
        .iter()
        .filter(|entry| entry.entry == rimz::transcript::TranscriptKind::Answer)
        .collect();
    assert_eq!(
        answers.len(),
        1,
        "replay must finish the answer keyed by the native ask id"
    );
    assert!(answers[0].id.is_some());
}

#[test]
fn crash_redo_arms_the_registered_teams_subscription() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "claude",
        "description: Claude base",
        "Follow instructions.",
    );
    crate::common::write_definition(
        &env,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "leader: coder\nstages: [Build]\nroles:\n  - role: coder\n    profile: worker\n    owns: [Build]\n    signals: [{signal: probe.done, prompt: Continue.}]",
        "Complete the work.",
    );
    rimz::harness::team_notes::register(
        &env.store(),
        &env.project_root,
        "forge",
        &toml::from_str("stages = ['Build']").unwrap(),
        rimz::harness::team_notes::Launch::Resume,
    )
    .unwrap();
    std::fs::write(
        env.project_root.join(".rimz/team/blackboard.md"),
        "# Work\nStage: Build (@coder)\n",
    )
    .unwrap();
    crate::common::wait::seed_launch_lane(
        &env,
        "subscription-replay",
        "worker",
        crate::common::wait::stamped_lane(&env, &env.project_root, "alpha"),
        Some("forge"),
    );
    let mut frame = stop_frame(&env);
    frame.event = Some("SessionStart".into());
    frame.payload = json!({"session_id": "subscription-replay"}).to_string();
    frame.env.extend([
        ("RIMZ_TEAM".into(), "forge".into()),
        ("RIMZ_AGENT_ROLE".into(), "coder".into()),
        ("RIMZ_AGENT_NAME".into(), "worker".into()),
    ]);
    append_frame(&env, frame);
    kill_apply_after_locked_phase(&env);
    once(&env);
    let path = env.store().paths().root.join("records/loop-instances.json");
    let tasks: BTreeMap<String, Value> =
        serde_json::from_slice(&std::fs::read(&path).unwrap_or_else(|error| {
            assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
            b"{}".to_vec()
        }))
        .unwrap();
    assert!(
        tasks.contains_key("team-forge-alpha-coder-probe-done"),
        "replay must arm a standing subscription, not only the stage delivery: {tasks:?}"
    );
}

fn kill_apply_after_locked_phase(env: &Env) {
    let (mut drainer, release) = paused_drainer(env, "RIMZ_TEST_HOOK_DRAIN_AFTER_LOCKED_APPLY");
    let children = rimz::proc::children(drainer.id());
    assert_eq!(children.len(), 1, "{children:?}");
    drainer.kill().unwrap();
    drainer.wait().unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(children[0] as i32),
        nix::sys::signal::Signal::SIGKILL,
    )
    .unwrap();
    drop(release);
}

#[test]
fn crash_redo_records_the_prompt_after_the_lifecycle_batch() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut frame = stop_frame(&env);
    frame.event = Some("UserPromptSubmit".into());
    frame.payload =
        json!({"session_id": "drain-session", "prompt": "keep this prompt"}).to_string();
    let (frame, _) = append_frame(&env, frame);
    kill_apply_after_locked_phase(&env);
    once(&env);
    let entries = rimz::transcript::read_all(env.store().paths()).unwrap();
    let prompts: Vec<_> = entries
        .iter()
        .filter(|entry| entry.entry == rimz::transcript::TranscriptKind::Prompt)
        .collect();
    assert_eq!(prompts.len(), 1, "replay must finish the prompt write");
    assert_eq!(prompts[0].text, "keep this prompt");
    assert_eq!(prompts[0].ingress.as_ref(), Some(&frame.event_id));
    assert_eq!(derived(&env, &frame.event_id).len(), 1);
}

#[test]
fn reaped_session_is_not_part_of_a_crash_redo() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut dead = rimz::agents::AgentLifecycleObservation::new(
        Some("dead-reap-session".into()),
        LifecycleSignal::Registered,
    );
    dead.agent_pid = Some(u32::MAX);
    rimz::store::event_log::append(
        &store.paths().events_log,
        &rimz::EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &dead,
        ),
    )
    .unwrap();
    let stamp = store.paths().cache_dir.join("dead-reap.stamp");
    if stamp.exists() {
        std::fs::remove_file(stamp).unwrap();
    }
    let mut frame = stop_frame(&env);
    frame.ts -= Duration::from_secs(10);
    let (frame, _) = append_frame(&env, frame);
    let reap_started = Timestamp::now();
    let (mut drainer, release) = paused_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY");
    let before = env.read_events();
    drainer.kill().unwrap();
    drainer.wait().unwrap();
    drop(release);
    let reaped: Vec<_> = before
        .iter()
        .filter(|event| {
            matches!(event.kind(), EventKind::AgentLifecycle(payload)
                if payload.event_name.as_deref() == Some("ReapedDead")
                    && payload.observation.agent_id.as_deref() == Some("dead-reap-session"))
        })
        .collect();
    assert_eq!(reaped.len(), 1, "apply must reap the dead session");
    assert!(reaped[0].ingress.is_none(), "reaping is not a frame effect");
    assert!(
        serde_json::to_value(reaped[0])
            .unwrap()
            .get("ingress")
            .is_none()
    );
    assert!(
        reaped[0].timestamp >= reap_started,
        "reaping must use wall-clock time"
    );
    once(&env);
    assert_eq!(
        serde_json::to_value(env.read_events()).unwrap(),
        serde_json::to_value(before).unwrap(),
        "redo must not append another end"
    );
    let own = derived(&env, &frame.event_id);
    assert_eq!(own.len(), 1);
    assert!(
        own.iter().all(|event| {
            matches!(event.kind(), EventKind::AgentLifecycle(payload)
            if payload.observation.agent_id.as_deref() == Some("drain-session"))
        }),
        "recovery must only find this frame's session"
    );
}

#[test]
fn crash_redo_does_not_repeat_the_prompt_after_the_effects() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut frame = stop_frame(&env);
    frame.event = Some("UserPromptSubmit".into());
    frame.payload =
        json!({"session_id": "drain-session", "prompt": "keep this prompt"}).to_string();
    let (frame, _) = append_frame(&env, frame);
    let (mut drainer, release) = paused_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY");
    let before = rimz::transcript::read_all(env.store().paths()).unwrap();
    assert_eq!(before.len(), 1);
    drainer.kill().unwrap();
    drainer.wait().unwrap();
    drop(release);
    once(&env);
    let after = rimz::transcript::read_all(env.store().paths()).unwrap();
    assert_eq!(after, before, "replay must not append its prompt again");
    assert_eq!(after[0].ingress.as_ref(), Some(&frame.event_id));
    assert_eq!(derived(&env, &frame.event_id).len(), 1);
}

#[test]
fn crash_redo_closes_the_working_span_at_the_ingress_time() {
    let env = Env::new();
    env.record(&env.project_root);
    let started = Timestamp::now() - Duration::from_secs(10);
    let mut prompt = stop_frame(&env);
    prompt.ts = started;
    prompt.event = Some("UserPromptSubmit".into());
    prompt.payload = json!({"session_id": "drain-session", "prompt": "work on this"}).to_string();
    let mut apply = env.rimz();
    apply
        .args(["hooks", "apply"])
        .stdin(std::process::Stdio::piped());
    let output = env
        .spawn_payload(apply, &serde_json::to_string(&prompt).unwrap())
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let mut stop = stop_frame(&env);
    stop.ts = started + Duration::from_secs(10);
    let (stop, _) = append_frame(&env, stop);
    kill_apply_after_locked_phase(&env);
    once(&env);
    let store = env.store();
    let records = rimz::store::active_time::read_for_keys(
        store.runtime_paths(),
        [("claude", "drain-session")],
    );
    assert_eq!(records.len(), 1);
    assert!(!records[0].active, "replay must close the working span");
    assert_eq!(records[0].last_progress, stop.ts);
    assert_eq!(records[0].credited_ms, 10_000);
}

#[test]
fn redo_after_crash_applies_each_frame_once() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut observation = rimz::agents::AgentLifecycleObservation::new(
        Some("drain-session".into()),
        LifecycleSignal::Registered,
    );
    observation.launch.team = Some("drain-team".into());
    observation.worktree_path = Some(env.project_root.display().to_string());
    observation.runtime_owner = Some(rimz::store::runtime::process_owner(
        rimz::RuntimeOwnerKind::Agent,
        "drain-session",
        env.agent_owner_pid(),
    ));
    for signal in [
        LifecycleSignal::Registered,
        LifecycleSignal::TurnStarted { turn_id: None },
    ] {
        observation.signal = signal;
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name: "fixture",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
    }
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "finish".into(),
        env.project_root.clone(),
    );
    run.agent_id = Some("drain-session".into());
    run.status = rimz::store::run::RunStatus::Running;
    rimz::harness::run::create(store.paths(), &run).unwrap();
    let wake = std::os::unix::net::UnixDatagram::bind(
        store
            .runtime_paths()
            .sock_dir
            .join(format!("run.{}.sock", run.run_id.short())),
    )
    .unwrap();
    wake.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut frame = stop_frame(&env);
    frame
        .env
        .insert("RIMZ_RUN_ID".into(), run.run_id.to_string());
    let (frame, end) = append_frame(&env, frame);
    let (mut first, blocked) = paused_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY");
    let events = derived(&env, &frame.event_id);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.kind(), EventKind::AgentLifecycle(_)))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.kind(), EventKind::Signal(_)))
            .count(),
        1,
        "the normal path records team.idle once"
    );
    let cursor = ingress::read_cursor(store.paths()).unwrap();
    assert_eq!(
        (cursor.applied, cursor.claimed),
        (0, end),
        "signals fire before the applied cursor advances"
    );
    let mut bytes = [0; 1024];
    let received = wake.recv(&mut bytes).unwrap();
    let first_wake: Value = serde_json::from_slice(&bytes[..received]).unwrap();
    let completed = rimz::harness::run::load(store.paths(), &run.run_id).unwrap();
    assert_eq!(completed.status, rimz::store::run::RunStatus::Completed);
    let transcript = rimz::transcript::read_all(store.paths()).unwrap();
    assert!(
        !transcript.is_empty(),
        "the normal path records the unkeyed Stop text"
    );
    first.kill().unwrap();
    first.wait().unwrap();
    drop(blocked);
    once(&env);
    assert_eq!(
        derived(&env, &frame.event_id)
            .iter()
            .map(|event| &event.event_id)
            .collect::<Vec<_>>(),
        events
            .iter()
            .map(|event| &event.event_id)
            .collect::<Vec<_>>(),
        "redo must not append a second derived event"
    );
    let received = wake.recv(&mut bytes).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes[..received]).unwrap(),
        first_wake,
        "the idempotent terminal wake is resent"
    );
    assert_eq!(
        rimz::harness::run::load(store.paths(), &run.run_id).unwrap(),
        completed,
        "terminal settlement is sticky"
    );
    assert_eq!(
        rimz::transcript::read_all(store.paths()).unwrap().len(),
        transcript.len(),
        "redo skips unkeyed transcript appends"
    );

    let stage = Env::new();
    stage.record(&stage.project_root);
    stage.install_agent_hooks("claude");
    crate::common::write_definition(
        &stage,
        "agents",
        "claude",
        "description: Claude base",
        "Follow instructions.",
    );
    crate::common::write_definition(
        &stage,
        "agents",
        "worker",
        "description: Worker\nharness: claude\ntools: []",
        "",
    );
    crate::common::write_definition(
        &stage,
        "teams",
        "forge",
        "leader: coder\nstages: [Build]\nroles:\n  - role: coder\n    profile: worker\n    owns: [Build]",
        "Complete the work.",
    );
    rimz::harness::team_notes::register(
        &stage.store(),
        &stage.project_root,
        "forge",
        &toml::from_str("stages = ['Build']").unwrap(),
        rimz::harness::team_notes::Launch::Resume,
    )
    .unwrap();
    std::fs::write(
        stage.project_root.join(".rimz/team/blackboard.md"),
        "# Work\nStage: Build (@coder)\n",
    )
    .unwrap();
    crate::common::wait::seed_launch_lane(
        &stage,
        "stage-session",
        "worker",
        crate::common::wait::stamped_lane(&stage, &stage.project_root, "alpha"),
        Some("forge"),
    );
    let mut frame = stop_frame(&stage);
    frame.event = Some("SessionStart".into());
    frame.payload = json!({"session_id": "stage-session"}).to_string();
    frame.env.extend([
        ("RIMZ_TEAM".into(), "forge".into()),
        ("RIMZ_AGENT_ROLE".into(), "coder".into()),
        ("RIMZ_AGENT_NAME".into(), "worker".into()),
    ]);
    let (frame, _) = append_frame(&stage, frame);
    let (mut first, blocked) = paused_drainer(&stage, "RIMZ_TEST_HOOK_DRAIN_AFTER_LOCKED_APPLY");
    assert_eq!(derived(&stage, &frame.event_id).len(), 1);
    first.kill().unwrap();
    first.wait().unwrap();
    drop(blocked);
    once(&stage);
    let events = derived(&stage, &frame.event_id);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.kind(), EventKind::Signal(_))),
        "replayed stage re-wake must not append or fire a signal"
    );
    let notices = stage.store().list_pending_messages().unwrap();
    assert_eq!(
        notices.len(),
        1,
        "recovery re-runs the keyed stage delivery: {}",
        std::fs::read_to_string(stage.store().paths().hook_drainer_log()).unwrap_or_default()
    );
    assert!(matches!(
        notices[0].sender,
        rimz::store::message::MessageSender::Harness {
            notice: rimz::store::message::HarnessNotice::Stage
        }
    ));
}

#[test]
fn drained_log_is_truncated_and_cursor_reset() {
    let env = Env::new();
    env.record(&env.project_root);
    for (session, name, channel, pane_key, pane) in [
        ("first-session", "first", "alpha", "TMUX_PANE", "%45"),
        ("second-session", "second", "beta", "ZELLIJ_PANE_ID", "53"),
    ] {
        crate::common::wait::seed_launch_lane(
            &env,
            session,
            name,
            crate::common::wait::stamped_lane(&env, &env.project_root, channel),
            None,
        );
        let mut frame = stop_frame(&env);
        frame.event = Some("SessionStart".into());
        frame.payload = json!({"session_id": session}).to_string();
        frame.env.insert("RIMZ_AGENT_NAME".into(), name.into());
        frame.env.insert(pane_key.into(), pane.into());
        let home = env.project_root.join(format!("home-{name}"));
        let project = home.join("projects").join("room");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(format!("{session}.jsonl")), "").unwrap();
        frame
            .env
            .insert("CLAUDE_CONFIG_DIR".into(), home.display().to_string());
        let (frame, _) = append_frame(&env, frame);
        // Both frames are queued before one drainer observes either environment.
        assert!(derived(&env, &frame.event_id).is_empty());
    }
    let store = env.store();
    let mut drainer = drain_command(&env)
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "1000")
        .env("CLAUDE_CODE_ENVIRONMENT_KIND", "bridge")
        .spawn()
        .unwrap();
    let _lease = drainer_connection(&store, Some(&mut drainer));
    let output = drain_command(&env)
        .arg("--once")
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "1000")
        .env("CLAUDE_CODE_ENVIRONMENT_KIND", "bridge")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    assert_eq!(
        env.read_events()
            .iter()
            .filter(|event| event.ingress.is_some()
                && matches!(event.kind(), EventKind::AgentLifecycle(_)))
            .count(),
        2,
        "accepted frames must not inherit the drainer's ingress policy"
    );
    let agents = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents;
    for (session, name, channel, pane) in [
        ("first-session", "first", "alpha", "tmux:%45"),
        ("second-session", "second", "beta", "zellij:terminal_53"),
    ] {
        let agent = agents
            .iter()
            .find(|agent| agent.agent_id.as_str() == session)
            .unwrap();
        assert_eq!(agent.name.as_deref(), Some(name));
        assert_eq!(agent.channel.as_deref(), Some(channel));
        assert_eq!(
            rimz::store::agent_context::read_one(store.runtime_paths(), "claude", session)
                .and_then(|record| record.transcript_path),
            Some(
                env.project_root
                    .join(format!("home-{name}/projects/room/{session}.jsonl"))
                    .display()
                    .to_string()
            ),
            "context enrichment uses this frame's provider home"
        );
        assert_eq!(
            agent
                .pane
                .as_ref()
                .map(|pane| pane.pane_id.to_string())
                .as_deref(),
            Some(pane)
        );
    }
    assert_eq!(
        std::fs::metadata(&store.paths().hook_ingress_log)
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        ingress::read_cursor(store.paths()).unwrap(),
        HookDrainCursor {
            applied_frames: Some(0),
            ..HookDrainCursor::default()
        }
    );
    use std::os::unix::fs::PermissionsExt as _;
    let socket = store.runtime_paths().hook_drainer_socket_path();
    assert_eq!(
        std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let mut reply_frame = stop_frame(&env);
    reply_frame.source = AgentKind::new_unchecked("antigravity");
    reply_frame.event = Some("PreInvocation".into());
    reply_frame.payload = json!({
        "conversationId": "antigravity-session",
        "workspacePaths": [&env.project_root],
        "invocationNum": 0,
    })
    .to_string();
    let (reply_frame, through) = append_frame(&env, reply_frame);
    let mut stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    writeln!(
        stream,
        "{}",
        json!({"through": through, "reply_for": reply_frame.event_id})
    )
    .unwrap();
    use std::io::BufRead as _;
    let mut reply = String::new();
    std::io::BufReader::new(stream)
        .read_line(&mut reply)
        .unwrap();
    let reply: Value = serde_json::from_str(&reply).unwrap();
    assert!(reply["applied"].as_u64().unwrap() >= through);
    assert_eq!(
        reply["reply"],
        json!({}),
        "the decision reply stays on the private wire"
    );
    assert_eq!(
        std::fs::metadata(&store.paths().hook_ingress_log)
            .unwrap()
            .len(),
        0
    );
    drainer.kill().unwrap();
    drainer.wait().unwrap();
    let fallback = Env::new();
    fallback.record(&fallback.project_root);
    let (frame, _) = append_stop(&fallback);
    let output = drain_command(&fallback)
        .arg("--once")
        .env("RIMZ_BIN", fallback.project_root.join("missing-rimz"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    assert_eq!(
        derived(&fallback, &frame.event_id).len(),
        1,
        "a failed spawn drains inline"
    );
    assert!(
        !fallback
            .store()
            .runtime_paths()
            .hook_drainer_socket_path()
            .exists()
    );
}

#[test]
fn idle_exit_closes_the_socket_before_the_final_drain() {
    use std::os::unix::net::UnixListener;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let barrier = store.runtime_paths().sock_dir.join("final-drain.sock");
    let listener = UnixListener::bind(&barrier).unwrap();
    let before = store
        .runtime_paths()
        .sock_dir
        .join("before-final-drain.sock");
    let before_listener = UnixListener::bind(&before).unwrap();
    let mut drainer = drain_command(&env)
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "50")
        .env("RIMZ_TEST_HOOK_DRAIN_BEFORE_FINAL_DRAIN", &before)
        .env("RIMZ_TEST_HOOK_DRAIN_AFTER_FINAL_DRAIN", &barrier)
        .spawn()
        .unwrap();
    let mut start = apply_barrier(
        &store,
        Some(&mut drainer),
        &before_listener,
        "apply never reached its barrier",
    );
    let socket = store.runtime_paths().hook_drainer_socket_path();
    assert!(
        !socket.exists(),
        "the socket must already be gone before the final drain starts"
    );
    start.write_all(&[1]).unwrap();
    let mut release = apply_barrier(
        &store,
        Some(&mut drainer),
        &listener,
        "apply never reached its barrier",
    );
    assert!(
        !socket.exists(),
        "the socket must already be gone when the final drain has read to end"
    );
    let output = env
        .spawn_payload(
            env.hook_command("claude"),
            &json!({"hook_event_name": "Stop", "session_id": "after-final-drain"}).to_string(),
        )
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    release.write_all(&[1]).unwrap();
    assert!(drainer.wait().unwrap().success());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if env.read_events().iter().any(|event| {
            event.method == "agent.lifecycle"
                && event.params_value()["agent_id"] == "after-final-drain"
                && event.ingress.is_some()
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "a hook after the final empty read must be applied without another nudge"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(socket.exists(), "the arriving hook must elect a successor");
}

#[test]
fn idle_drainer_exits_and_the_next_hook_spawns_a_successor() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let paths = store.runtime_paths();
    let wait = || Instant::now() + Duration::from_secs(30);
    let fire = |command: Command, session: &str| {
        let output = env
            .spawn_payload(
                command,
                &json!({"hook_event_name": "Stop", "session_id": session}).to_string(),
            )
            .wait_with_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    // The test never drains: a frame applied here was applied by the resident the hook elected.
    let applied = |session: &str| {
        let deadline = wait();
        loop {
            let events = env.read_events();
            if let Some(ingress) = events.iter().find_map(|event| {
                (event.method == "agent.lifecycle" && event.params_value()["agent_id"] == session)
                    .then(|| event.ingress.clone())
                    .flatten()
            }) {
                let derived = derived(&env, &ingress);
                assert_eq!(derived.len(), 1, "{derived:#?}");
                return;
            }
            assert!(
                Instant::now() < deadline,
                "resident never applied {session}: {events:#?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    let mut first = env.hook_command("claude");
    first.env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "1000");
    fire(first, "idle-first");
    applied("idle-first");

    // The resident holds its lifetime lock until after it has unlinked its socket.
    let deadline = wait();
    while WorkspaceLock::try_acquire(&paths.hook_drainer_lock())
        .unwrap()
        .is_none()
    {
        assert!(
            Instant::now() < deadline,
            "idle drainer never released its lifetime lock"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let socket = paths.hook_drainer_socket_path();
    assert!(!socket.exists(), "idle drainer must unlink its socket");

    fire(env.hook_command("claude"), "idle-next");
    applied("idle-next");
    let deadline = wait();
    while let Err(error) = std::os::unix::net::UnixStream::connect(&socket) {
        assert!(
            Instant::now() < deadline,
            "successor never bound its socket: {error}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn two_starters_elect_one_drainer() {
    let env = Env::new();
    env.record(&env.project_root);
    let (frame, _) = append_stop(&env);
    let mut first = drain_command(&env)
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "500")
        .spawn()
        .unwrap();
    let mut second = drain_command(&env)
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "500")
        .spawn()
        .unwrap();
    assert!(first.wait().unwrap().success());
    assert!(second.wait().unwrap().success());
    assert_eq!(
        derived(&env, &frame.event_id).len(),
        1,
        "one elected drainer applies the frame"
    );
    assert!(
        WorkspaceLock::try_acquire(&env.store().runtime_paths().hook_drainer_lock())
            .unwrap()
            .is_some()
    );
}

#[test]
fn stop_appends_one_frame_and_the_drainer_derives_the_lifecycle_event() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let socket =
        std::os::unix::net::UnixListener::bind(store.runtime_paths().hook_drainer_socket_path())
            .unwrap();
    let before = env.read_events();
    let output = env
        .spawn_hook(
            "codex",
            &json!({
                "hook_event_name": "Stop", "session_id": "queued-stop",
                "last_assistant_message": "finished"
            })
            .to_string(),
        )
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        env.read_events(),
        before,
        "the hook must not fold lifecycle state"
    );
    let (frames, end) = ingress::read_from_offset(store.paths(), 0).unwrap();
    assert_eq!(frames.len(), 1, "one raw frame per accepted hook");
    assert_eq!(frames[0].0.source.as_str(), "codex");
    assert_eq!(
        frames[0].0.env["RIMZ_AGENT_PID"],
        env.agent_owner_pid().to_string()
    );
    drop(socket);
    std::fs::remove_file(store.runtime_paths().hook_drainer_socket_path()).unwrap();
    drop(lifetime);
    env.drain_hooks();
    let events = derived(&env, &frames[0].0.event_id);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.kind(), EventKind::AgentLifecycle(_)))
            .count(),
        1,
        "{events:?}"
    );
    // A completed tail is acknowledged before the log and cursor are reset together.
    assert!(end > 0);
    assert_eq!(
        ingress::read_cursor(store.paths()).unwrap(),
        HookDrainCursor {
            applied_frames: Some(0),
            ..HookDrainCursor::default()
        }
    );
}

#[test]
fn user_prompt_submit_reply_arrives_through_the_drainer() {
    use rimz::store::message::{DeliveryGate, HarnessNotice, MessageRecord, MessageSender};

    for source in ["claude", "codex"] {
        let env = Env::new();
        crate::common::git::init_repo(&env.project_root);
        env.record(&env.project_root);
        let store = env.store();
        let log = store.paths().hook_drainer_log();
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        let mut drainer = drain_command(&env)
            .env("RIMZ_TEST_HOOK_DRAIN_TIMING", "1")
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let _lease = drainer_connection(&store, Some(&mut drainer));
        let feed = |prompt: &str| {
            let mut command = env.hook_command(source);
            command
                .env("RIMZ_RUNTIME_ENV", "1")
                .env("RIMZ_TEST_HOOK_REPLY_WAIT_MS", "30000");
            let output = env
                .spawn_payload(
                    command,
                    &json!({
                        "hook_event_name": "UserPromptSubmit",
                        "session_id": "reply-root",
                        "prompt": prompt
                    })
                    .to_string(),
                )
                .wait_with_output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        };

        let first: Value = serde_json::from_str(&feed("question")).unwrap();
        assert!(
            first["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .contains("$ git status --short --branch")
        );
        assert_eq!(feed("follow up"), "", "second plain prompt gets no block");

        let seat = rimz::testkit::agent_state(source, "reply-root", Timestamp::now());
        let notice = MessageRecord::new(
            env.workspace_id.clone(),
            &seat,
            "Review is yours.".into(),
            DeliveryGate::Done,
        )
        .with_sender(MessageSender::Harness {
            notice: HarnessNotice::Stage,
        });
        store.queue_message(&notice, "drain-test").unwrap();
        store
            .record_sent_batch(std::slice::from_ref(&notice), "drain-test")
            .unwrap();
        let staged: Value = serde_json::from_str(&feed(
            "Type: STAGE\nFrom: @rimz\nContent:\nReview is yours.",
        ))
        .unwrap();
        assert!(
            staged["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .contains("$ git status --short --branch"),
            "later stage notice arrives through the drainer: {staged}"
        );
        assert!(
            env.store()
                .runtime_paths()
                .hook_drainer_socket_path()
                .exists(),
            "the stage-notice reply must come from the elected drainer"
        );
        assert!(
            env.read_events()
                .iter()
                .any(|event| event.ingress.is_some())
        );
        // A stop, not an idle exit, ends the drainer: a short idle window could close the
        // listener on the lease still in its backlog, and an elected drainer without the
        // timing variable would then serve the frame.
        let mut stop = drainer_connection(&store, Some(&mut drainer));
        writeln!(stop, "{}", json!({"through": 0, "stop": true})).unwrap();
        assert!(drainer.wait().unwrap().success());
        let records = timing_records(&std::fs::read(log).unwrap());
        let ids: std::collections::HashSet<_> = env
            .read_events()
            .into_iter()
            .filter_map(|event| event.ingress)
            .collect();
        assert_eq!(records.len(), ids.len(), "{records:?}");
        for record in records {
            assert!(ids.iter().any(|id| record["ingress"] == id.as_str()));
            assert_eq!(record["hook_event"], "UserPromptSubmit");
            assert_eq!(record["applied"], true);
        }
    }
}

#[test]
fn first_user_prompt_submit_replies_from_frontend_when_the_drainer_is_late() {
    for source in ["claude", "codex"] {
        let env = Env::new();
        crate::common::git::init_repo(&env.project_root);
        env.record(&env.project_root);
        let store = env.store();
        let _lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(
            store.runtime_paths().hook_drainer_socket_path(),
        )
        .unwrap();

        // First prompt replies from the hook frontend without waiting on the unanswered drainer,
        // even with the reply wait overridden long.
        let mut first = env.hook_command(source);
        first
            .env("RIMZ_RUNTIME_ENV", "1")
            .env("RIMZ_TEST_HOOK_REPLY_WAIT_MS", "30000");
        let started = Instant::now();
        let output = env
            .spawn_payload(
                first,
                &json!({
                    "hook_event_name": "UserPromptSubmit",
                    "session_id": "late-root",
                    "prompt": "question"
                })
                .to_string(),
            )
            .wait_with_output()
            .unwrap();
        let elapsed = started.elapsed();
        assert!(output.status.success(), "{source}: {output:?}");
        assert!(
            elapsed < Duration::from_secs(10),
            "{source}: first prompt must not spend the 30 s reply wait ({elapsed:?})"
        );
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
            panic!(
                "{source}: first prompt must carry Environment block even when drainer is late: {err}; stdout={:?}",
                String::from_utf8_lossy(&output.stdout)
            )
        });
        assert!(
            reply["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .is_some_and(|context| context.contains("$ git status --short --branch")),
            "{source}: {reply}"
        );
        assert!(env.read_events().is_empty());

        // Second prompt of the same conversation waits on the drainer and stays neutral on miss.
        let mut second = env.hook_command(source);
        second
            .env("RIMZ_RUNTIME_ENV", "1")
            .env("RIMZ_TEST_HOOK_REPLY_WAIT_MS", "100");
        let second_out = env
            .spawn_payload(
                second,
                &json!({
                    "hook_event_name": "UserPromptSubmit",
                    "session_id": "late-root",
                    "prompt": "follow up"
                })
                .to_string(),
            )
            .wait_with_output()
            .unwrap();
        assert!(second_out.status.success(), "{source}: {second_out:?}");
        assert!(
            second_out.stdout.is_empty(),
            "{source}: second prompt with late drainer stays neutral: {second_out:?}"
        );
        assert_eq!(
            ingress::read_from_offset(store.paths(), 0).unwrap().0.len(),
            2
        );
    }
}

#[test]
fn first_prompt_with_stage_notice_replies_with_one_block() {
    use rimz::store::message::{DeliveryGate, HarnessNotice, MessageRecord, MessageSender};

    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.record(&env.project_root);
    let store = env.store();
    let mut drainer = drain_command(&env).spawn().unwrap();
    let _lease = drainer_connection(&store, Some(&mut drainer));

    let seat = rimz::testkit::agent_state("claude", "first-stage", Timestamp::now());
    let notice = MessageRecord::new(
        env.workspace_id.clone(),
        &seat,
        "Explore is yours.".into(),
        DeliveryGate::Done,
    )
    .with_sender(MessageSender::Harness {
        notice: HarnessNotice::Stage,
    });
    store.queue_message(&notice, "drain-test").unwrap();
    store
        .record_sent_batch(std::slice::from_ref(&notice), "drain-test")
        .unwrap();

    let mut command = env.hook_command("claude");
    command
        .env("RIMZ_RUNTIME_ENV", "1")
        .env("RIMZ_TEST_HOOK_REPLY_WAIT_MS", "30000");
    let output = env
        .spawn_payload(
            command,
            &json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": "first-stage",
                "prompt": "Type: STAGE\nFrom: @rimz\nContent:\nExplore is yours."
            })
            .to_string(),
        )
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    let context = reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert_eq!(context.matches("<system_reminder>").count(), 1, "{context}");
    assert_eq!(context.matches("### Environment").count(), 1, "{context}");

    // Follow-up plain prompt gets no block because the first prompt spent the claim.
    let mut second = env.hook_command("claude");
    second
        .env("RIMZ_RUNTIME_ENV", "1")
        .env("RIMZ_TEST_HOOK_REPLY_WAIT_MS", "30000");
    let second_out = env
        .spawn_payload(
            second,
            &json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": "first-stage",
                "prompt": "plain follow-up"
            })
            .to_string(),
        )
        .wait_with_output()
        .unwrap();
    assert!(second_out.status.success(), "{second_out:?}");
    assert!(second_out.stdout.is_empty(), "{second_out:?}");

    let mut stop = drainer_connection(&store, Some(&mut drainer));
    writeln!(stop, "{}", json!({"through": 0, "stop": true})).unwrap();
    assert!(drainer.wait().unwrap().success());
}

#[test]
fn frontend_runtime_env_respects_process_session_and_exclusions() {
    let env = Env::new();
    crate::common::git::init_repo(&env.project_root);
    env.record(&env.project_root);
    let store = env.store();
    // Unanswered drainer socket guarantees every non-empty reply came from the frontend.
    let _lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let _socket =
        std::os::unix::net::UnixListener::bind(store.runtime_paths().hook_drainer_socket_path())
            .unwrap();

    let feed = |source: &str, pid: u32, switch: bool, wait_ms: &str, payload: Value| {
        let mut command = env.hook_command(source);
        command
            .env("RIMZ_AGENT_PID", pid.to_string())
            .env("RIMZ_TEST_HOOK_REPLY_WAIT_MS", wait_ms);
        if switch {
            command.env("RIMZ_RUNTIME_ENV", "1");
        }
        let output = env
            .spawn_payload(command, &payload.to_string())
            .wait_with_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };

    let pid_a = env.agent_owner_pid();
    // Unstamped launch gets no block.
    assert_eq!(
        feed(
            "claude",
            pid_a,
            false,
            "100",
            json!({"hook_event_name": "UserPromptSubmit", "session_id": "sess-1", "prompt": "hi"})
        ),
        ""
    );
    // Native child gets no block and does not spend the root session's marker.
    assert_eq!(
        feed(
            "claude",
            pid_a,
            true,
            "100",
            json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": "sess-1",
                "agent_id": "native-child",
                "prompt": "hi"
            })
        ),
        ""
    );
    // Root first prompt succeeds without waiting.
    let first: Value = serde_json::from_str(&feed(
        "claude",
        pid_a,
        true,
        "30000",
        json!({"hook_event_name": "UserPromptSubmit", "session_id": "sess-1", "prompt": "hi"}),
    ))
    .unwrap();
    assert!(
        first["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("$ git status --short --branch")
    );
    // New session id in the same process fires again.
    let new_session: Value = serde_json::from_str(&feed(
        "claude",
        pid_a,
        true,
        "30000",
        json!({"hook_event_name": "UserPromptSubmit", "session_id": "sess-2", "prompt": "hi"}),
    ))
    .unwrap();
    assert!(
        new_session["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("$ git status --short --branch")
    );
    // Same session id in a new provider process fires again.
    let mut second_owner = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let new_process: Value = serde_json::from_str(&feed(
        "claude",
        second_owner.id(),
        true,
        "30000",
        json!({"hook_event_name": "UserPromptSubmit", "session_id": "sess-1", "prompt": "hi"}),
    ))
    .unwrap();
    let _ = second_owner.kill();
    let _ = second_owner.wait();
    assert!(
        new_process["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("$ git status --short --branch")
    );
    // Codex side conversation spends its marker at fork SessionStart even with no drainer.
    assert_eq!(
        feed(
            "codex",
            pid_a,
            true,
            "100",
            json!({
                "hook_event_name": "SessionStart",
                "session_id": "codex-side",
                "source": "fork",
                "transcript_path": null
            })
        ),
        ""
    );
    assert_eq!(
        feed(
            "codex",
            pid_a,
            true,
            "100",
            json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": "codex-side",
                "transcript_path": null,
                "prompt": "side question"
            })
        ),
        "",
        "codex side conversation must get no frontend block"
    );
}

#[test]
fn copilot_native_child_does_not_claim_its_parents_due_rung() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let _lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let _socket =
        std::os::unix::net::UnixListener::bind(store.runtime_paths().hook_drainer_socket_path())
            .unwrap();
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("copilot"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    run.agent_id = Some("parent-session".into());
    run.status = rimz::store::run::RunStatus::Running;
    run.timeout = Some(Duration::from_secs(1800));
    run.warn = vec![Duration::from_secs(360)];
    run.deadline_at = Some(Timestamp::now() + Duration::from_secs(299));
    rimz::harness::run::create(store.paths(), &run).unwrap();
    let mut hook = env.hook_command("copilot");
    hook.args(["--event", "postToolUse"])
        .env("RIMZ_RUN_ID", run.run_id.as_str());
    let output = env.spawn_payload(hook, &json!({"sessionId": "toolu_child", "toolName": "edit", "toolArgs": {"path": "source.rs"}}).to_string()).wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        output.stdout.is_empty(),
        "a native child with no agent_id must not receive its parent's deadline: {output:?}"
    );
    assert!(
        rimz::harness::run::load(store.paths(), &run.run_id)
            .unwrap()
            .deadline_notice_at
            .is_none()
    );
}

#[test]
fn post_tool_use_rung_is_answered_without_the_drainer() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let _lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let _socket =
        std::os::unix::net::UnixListener::bind(store.runtime_paths().hook_drainer_socket_path())
            .unwrap();
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    run.status = rimz::store::run::RunStatus::Running;
    run.timeout = Some(Duration::from_secs(1800));
    run.warn = vec![Duration::from_secs(360), Duration::from_secs(180)];
    run.deadline_at = Some(Timestamp::now() + Duration::from_secs(299));
    rimz::harness::run::create(store.paths(), &run).unwrap();
    for (native_child, expects_reply) in [(true, false), (false, true), (false, false)] {
        let mut command = env.hook_command("claude");
        command.env("RIMZ_RUN_ID", run.run_id.as_str());
        let mut payload = json!({"hook_event_name": "PostToolUse", "session_id": "rung-root", "tool_name": "Read", "tool_input": {}, "tool_response": {}});
        if native_child {
            payload["agent_id"] = json!("native-child");
        }
        let output = env
            .spawn_payload(command, &payload.to_string())
            .wait_with_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(!output.stdout.is_empty(), expects_reply, "{output:?}");
        if expects_reply {
            let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert!(
                reply["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .unwrap()
                    .starts_with("<system_reminder>\n4m of 30m left.")
            );
        }
    }
    assert!(
        env.read_events().is_empty(),
        "rung selection must not apply lifecycle effects"
    );
    assert_eq!(
        ingress::read_from_offset(store.paths(), 0).unwrap().0.len(),
        3
    );
}

#[test]
fn leased_drainer_does_not_retain_unrequested_replies() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut drainer = drain_command(&env)
        .env("RIMZ_TEST_HOOK_REPLY_RETENTION_MS", "0")
        .spawn()
        .unwrap();
    let socket = store.runtime_paths().hook_drainer_socket_path();
    let _lease = wait_for_readiness(&store, Some(&mut drainer), "drainer did not listen", || {
        std::os::unix::net::UnixStream::connect(&socket).ok()
    });
    for _ in 0..3 {
        let mut frame = stop_frame(&env);
        frame.source = AgentKind::new_unchecked("antigravity");
        frame.event = Some("PreInvocation".into());
        frame.payload =
            json!({"conversationId": "unrequested-reply", "invocationNum": 0}).to_string();
        let (frame, end) = append_frame(&env, frame);
        rimz::hook_drain::drain_through(&store, end, None, Duration::from_secs(30)).unwrap();
        let receipt = rimz::hook_drain::drain_through(
            &store,
            end,
            Some(frame.event_id),
            Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(
            receipt.reply, None,
            "a lease must not preserve orphan replies"
        );
    }
    drainer.kill().unwrap();
    drainer.wait().unwrap();
}

#[test]
fn antigravity_hook_reply_arrives_through_the_drainer() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut drainer = drain_command(&env).spawn().unwrap();
    let _lease = drainer_connection(&store, Some(&mut drainer));
    let mut command = env.hook_command("antigravity");
    command.env("RIMZ_TEST_HOOK_REPLY_WAIT_MS", "30000");
    let output = env.spawn_payload(command, &json!({"hook_event_name": "Stop", "conversation_id": "native-reply", "invocationNum": 0}).to_string()).wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({"decision": ""})
    );
    assert!(
        env.store()
            .runtime_paths()
            .hook_drainer_socket_path()
            .exists(),
        "Antigravity must wait for its provider-reading decode"
    );
    drainer.kill().unwrap();
    drainer.wait().unwrap();
}

#[test]
fn antigravity_alias_waits_for_drainer_receipt() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let _lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let listener = UnixListener::bind(store.runtime_paths().hook_drainer_socket_path()).unwrap();
    let receipt = json!({"decision": "drainer-receipt"});
    let reply = receipt.clone();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        reader.read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        if request["reply_for"].is_string() {
            let body = json!({"applied": request["through"], "epoch": null, "reply": reply});
            writeln!(stream, "{body}").unwrap();
        }
        request
    });

    let mut command = env.hook_command("agy");
    command.env("RIMZ_TEST_HOOK_REPLY_WAIT_MS", "5000");
    let payload = r#"{"hook_event_name":"Stop","conversation_id":"alias-reply","invocationNum":0}"#;
    let output = env
        .spawn_payload(command, payload)
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let request = server.join().unwrap();
    assert!(
        request["reply_for"].is_string(),
        "agy alias must wait for a drainer receipt, not nudge: {request}"
    );
    let stdout: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stdout, receipt);
}

#[test]
fn antigravity_pre_invocation_injects_a_claimed_warning_and_leaves_the_stop_to_the_host() {
    use rimz::store::run::{RunRecord, RunStatus};
    use std::time::Duration;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut drainer = drain_command(&env).spawn().unwrap();
    let _lease = drainer_connection(&store, Some(&mut drainer));
    let mut record = RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("antigravity"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    record.agent_id = Some("agy-child".into());
    record.subagent = true;
    record.status = RunStatus::Running;
    record.timeout = Some(Duration::from_secs(1800));
    record.warn = vec![Duration::from_secs(180)];
    record.grace = Some(Duration::from_secs(180));
    record.deadline_at = Some(Timestamp::now() + Duration::from_secs(150));
    rimz::harness::run::create(store.paths(), &record).unwrap();
    let feed = |event: &str, conversation: &str| {
        let mut command = env.hook_command("antigravity");
        command
            .env("RIMZ_RUN_ID", record.run_id.as_str())
            .env("RIMZ_TEST_HOOK_REPLY_WAIT_MS", "30000");
        let payload = json!({"hookEventName": event, "conversationId": conversation, "invocationNum": 2, "initialNumSteps": 5});
        let output = env
            .spawn_payload(command, &payload.to_string())
            .wait_with_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let notice_at = || {
        rimz::harness::run::load(store.paths(), &record.run_id)
            .unwrap()
            .deadline_notice_at
    };

    assert_eq!(feed("PostInvocation", "agy-child"), json!({}));
    assert_eq!(feed("PreInvocation", "native-grandchild"), json!({}));
    assert_eq!(
        notice_at(),
        None,
        "a native child never claims its parent's rung"
    );
    assert_eq!(
        feed("PreInvocation", "agy-child"),
        json!({"injectSteps": [{"systemMessage": {"systemMessage": "<system_reminder>\n2m left. Wrap up now: finish only what is in flight, then report what is done, what is unverified, and what remains.\n</system_reminder>"}}]})
    );
    assert_eq!(
        feed("PreInvocation", "agy-child"),
        json!({}),
        "a rung is injected once"
    );
    let warned = notice_at();
    assert!(warned.is_some());

    let mut record = rimz::harness::run::load(store.paths(), &record.run_id).unwrap();
    record.deadline_at = Some(Timestamp::now() - Duration::from_secs(1));
    rimz::harness::run::create(store.paths(), &record).unwrap();
    assert_eq!(feed("PreInvocation", "agy-child"), json!({}));
    assert_eq!(
        notice_at(),
        warned,
        "the stop stays unclaimed, so the host interrupts at the deadline"
    );
    drainer.kill().unwrap();
    drainer.wait().unwrap();
}

#[test]
fn antigravity_reply_is_native_neutral_when_the_drainer_is_late() {
    payload_reply_without_drainer("antigravity", "PreInvocation", json!({}));
    payload_reply_without_drainer("antigravity", "Stop", json!({"decision": ""}));
}

fn payload_reply_without_drainer(source: &str, event: &str, expected: Value) {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let _lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let _socket =
        std::os::unix::net::UnixListener::bind(store.runtime_paths().hook_drainer_socket_path())
            .unwrap();
    let output = env.spawn_hook(source, &json!({"hook_event_name": event, "conversation_id": "payload-root", "session_id": "payload-root", "conversationId": "payload-root", "invocationNum": 0}).to_string()).wait_with_output().unwrap();
    assert!(output.status.success(), "{source}: {output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{expected}\n"),
        "{source}: native JSON must survive unavailable lifecycle decode"
    );
    assert_eq!(
        ingress::read_from_offset(store.paths(), 0).unwrap().0.len(),
        1,
        "reply must leave lifecycle work queued"
    );
    assert!(env.read_events().is_empty());
}

#[test]
fn failed_drainer_spawn_applies_the_ingress_inline() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut command = env.hook_command("claude");
    command.env("RIMZ_BIN", env.project_root.join("missing-rimz"));
    let output = env
        .spawn_payload(
            command,
            &json!({"hook_event_name": "Stop", "session_id": "inline-stop"}).to_string(),
        )
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(
        env.read_events()
            .iter()
            .any(|event| event.method == "agent.lifecycle" && event.ingress.is_some()),
        "a failed spawn must still apply the queued ingress"
    );
    assert!(
        !env.store()
            .runtime_paths()
            .hook_drainer_socket_path()
            .exists()
    );
}

#[test]
fn failed_inline_drain_keeps_the_durable_hook_successful() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let mut command = env.hook_command("claude");
    command.env("RIMZ_BIN", env.project_root.join("missing-rimz"));
    let output = env
        .spawn_payload(
            command,
            &json!({
                "hook_event_name": "SessionStart",
                "session_id": "durable-hook",
                "cwd": env.project_root,
            })
            .to_string(),
        )
        .wait_with_output()
        .unwrap();
    assert!(
        output.status.success(),
        "a drainer error after append must not fail the hook: {output:?}"
    );
    assert!(output.stdout.is_empty(), "{:?}", output.stdout);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("inline drain failed"),
        "{:?}",
        output.stderr
    );
    let (frames, _) = ingress::read_from_offset(store.paths(), 0).unwrap();
    assert_eq!(frames.len(), 1);
    assert!(env.read_events().is_empty());
    drop(lifetime);
    env.drain_hooks();
    assert_eq!(derived(&env, &frames[0].0.event_id).len(), 1);
}

#[test]
fn feed_queues_the_received_bytes_but_unread_tool_output() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let feed = |source: &str, payload: &str| {
        let mut command = env.hook_command(source);
        command.env("RIMZ_BIN", env.project_root.join("missing-rimz"));
        let output = env
            .spawn_payload(command, payload)
            .wait_with_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let read = json!({
        "hook_event_name": "PostToolUse", "session_id": "trim-session", "tool_name": "Read",
        "tool_input": {"file_path": "src/main.rs"}, "tool_use_id": "toolu_1",
        "tool_response": {"type": "text", "file": {"filePath": "src/main.rs", "content": "fn main() {}\n".repeat(500)}},
    })
    .to_string();
    // Spacing and key order a re-serialization would change.
    let stop = r#"{ "session_id": "trim-session", "hook_event_name": "Stop", "tool_response": {"b": 1, "a": 2} }"#;
    let qwen = r#"{ "hook_event_name": "PostToolUse", "session_id": "trim-qwen", "tool_name": "Read", "tool_response": {"b": 1, "a": 2} }"#;
    assert_eq!(
        feed("claude", &read),
        "",
        "the reply the full payload gives"
    );
    feed("claude", stop);
    feed("qwen", qwen);
    drop(lifetime);
    let (frames, _) = ingress::read_from_offset(store.paths(), 0).unwrap();
    let payloads: Vec<_> = frames
        .iter()
        .map(|(frame, _)| frame.payload.as_str())
        .collect();
    let mut trimmed: Value = serde_json::from_str(&read).unwrap();
    trimmed["tool_response"] = json!({});
    assert_eq!(payloads.len(), 3, "{payloads:?}");
    assert_eq!(serde_json::from_str::<Value>(payloads[0]).unwrap(), trimmed);
    assert_eq!(payloads[1..], [stop, qwen]);
}

#[test]
fn apply_child_returns_the_native_reply_and_stamps_its_frame() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut frame = stop_frame(&env);
    frame.source = AgentKind::new_unchecked("antigravity");
    frame.payload = json!({"conversation_id": "child-reply", "fullyIdle": true}).to_string();
    let mut command = env.rimz();
    command
        .args(["hooks", "apply"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = env
        .spawn_payload(
            command,
            &format!("{}\n", serde_json::to_string(&frame).unwrap()),
        )
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "{\"decision\":\"\"}\n",
        "the apply child owns decode and its native reply"
    );
    assert!(!derived(&env, &frame.event_id).is_empty());
}

#[test]
fn ingress_captures_only_the_declared_environment() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let _lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let _socket =
        std::os::unix::net::UnixListener::bind(store.runtime_paths().hook_drainer_socket_path())
            .unwrap();
    let mut command = env.hook_command("claude");
    command
        .env("RIMZ_CUSTOM_PIN", "captured")
        .env("PI_AGENT_DIR", "/tmp/pi")
        .env("ZELLIJ_SOCKET_DIR", "/tmp/hook-zellij")
        .env("TMUX", "/tmp/hook-tmux/default,123,0")
        .env("UNDECLARED_TOKEN", "not-captured");
    let output = env
        .spawn_payload(
            command,
            &json!({"hook_event_name": "Stop", "session_id": "env-capture"}).to_string(),
        )
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let (frames, _) = ingress::read_from_offset(store.paths(), 0).unwrap();
    let captured = &frames[0].0.env;
    assert_eq!(
        captured.get("RIMZ_CUSTOM_PIN").map(String::as_str),
        Some("captured"),
        "every RimZ pin is captured"
    );
    assert_eq!(
        captured.get("PI_AGENT_DIR").map(String::as_str),
        Some("/tmp/pi")
    );
    assert!(captured.contains_key("PATH"));
    assert_eq!(
        captured.get("ZELLIJ_SOCKET_DIR").map(String::as_str),
        Some("/tmp/hook-zellij")
    );
    assert_eq!(
        captured.get("TMUX").map(String::as_str),
        Some("/tmp/hook-tmux/default,123,0")
    );
    assert!(!captured.contains_key("UNDECLARED_TOKEN"));
}

#[test]
fn provider_sandbox_hook_uses_host_paths_without_a_scoped_mount_pin() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    // A stand-in drainer: the hook's nudge connects and spawns none, and nothing truncates the
    // frame before the read below.
    let _lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let _socket =
        std::os::unix::net::UnixListener::bind(store.runtime_paths().hook_drainer_socket_path())
            .unwrap();
    let mut command = env.hook_command("claude");
    let transcript = env.home_root.join("native-transcript.jsonl");
    std::fs::write(&transcript, "").unwrap();
    command
        .env("RIMZ_ISOLATION", "sandbox")
        .env_remove(rimz::config::Isolation::SCOPED_HOST_PATHS_ENV);
    let output = env.spawn_payload(command, &json!({"hook_event_name": "Stop", "session_id": "native-sandbox", "transcript_path": transcript}).to_string()).wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let (frames, _) = ingress::read_from_offset(store.paths(), 0).unwrap();
    assert_eq!(frames.len(), 1, "provider hooks use normal host ingress");
    let payload: serde_json::Value = serde_json::from_str(&frames[0].0.payload).unwrap();
    assert_eq!(payload["transcript_path"], transcript.display().to_string());
}

#[test]
fn sandbox_hook_without_a_host_drainer_applies_inline_without_ingress() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut command = env.hook_command("claude");
    command
        .env("RIMZ_ISOLATION", "scoped")
        .env("TMPDIR", "/tmp");
    let output = env
        .spawn_payload(
            command,
            &json!({"hook_event_name": "Stop", "session_id": "sandbox-inline"}).to_string(),
        )
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        ingress::read_from_offset(env.store().paths(), 0)
            .unwrap()
            .0
            .is_empty(),
        "an unreachable host drainer must not orphan a sandbox frame"
    );
    assert!(
        env.read_events()
            .iter()
            .any(|event| event.method == "agent.lifecycle" && event.ingress.is_none()),
        "fallback uses the caller's native view"
    );
    assert!(
        !env.store()
            .runtime_paths()
            .hook_drainer_socket_path()
            .exists(),
        "a sandbox hook must never spawn a worker"
    );
}

#[test]
fn sandbox_hook_without_the_mount_pin_applies_inline_with_a_live_drainer() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut drainer = drain_command(&env).spawn().unwrap();
    let lease = drainer_connection(&store, Some(&mut drainer));
    let ingress_before = std::fs::read(&store.paths().hook_ingress_log).ok();
    let mut command = env.hook_command("claude");
    command
        .env("RIMZ_ISOLATION", "scoped")
        .env_remove(rimz::config::Isolation::SCOPED_HOST_PATHS_ENV)
        .env("TMPDIR", "/tmp");
    let output = env
        .spawn_payload(
            command,
            &json!({"hook_event_name": "Stop", "session_id": "sandbox-unpinned"}).to_string(),
        )
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::fs::read(&store.paths().hook_ingress_log).ok(),
        ingress_before,
        "a caller without the mount pin must not append, even with a reachable drainer"
    );
    assert!(
        env.read_events().iter().any(|event| {
            event.method == "agent.lifecycle"
                && event.params_value()["agent_id"] == "sandbox-unpinned"
                && event.ingress.is_none()
        }),
        "the unpinned hook must derive its lifecycle in the caller's view"
    );
    assert!(drainer.try_wait().unwrap().is_none());
    drop(lease);
    drainer.kill().unwrap();
    drainer.wait().unwrap();
}

#[test]
fn sandbox_frame_without_the_mount_pin_is_diagnosed_not_applied() {
    let env = Env::new();
    env.record(&env.project_root);
    let mut frame = stop_frame(&env);
    frame.env.insert("RIMZ_ISOLATION".into(), "scoped".into());
    frame
        .env
        .remove(rimz::config::Isolation::SCOPED_HOST_PATHS_ENV);
    let (frame, _) = append_frame(&env, frame);
    once(&env);
    assert!(
        derived(&env, &frame.event_id).is_empty(),
        "a sandbox frame without its captured mount pin must not apply"
    );
    let diagnostic = std::fs::read_to_string(diag_log_path(&env)).unwrap_or_default();
    assert!(
        diagnostic.contains("hook_apply_failed")
            && diagnostic.contains("sandbox hook requires RIMZ_SANDBOX_HOST_PATHS"),
        "{diagnostic}"
    );
}

#[test]
fn sandbox_apply_preserves_the_mount_plans_tmp_checkout_and_provider_home() {
    use rimz::sandbox::{EnvPin, Mount, ProviderHome, SandboxInputs, SkillInputs};

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let checkout = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let day = home.path().join("sessions/2026/06/11");
    std::fs::create_dir_all(&day).unwrap();
    std::fs::write(day.join("rollout-2026-06-11T07-18-00-bound-session.jsonl"), format!("{}\n", json!({"timestamp": "2026-06-11T07:18:00.000Z", "type": "event_msg", "payload": {"type": "turn_error", "message": "You've hit your usage limit", "codexErrorInfo": "usageLimitExceeded"}}))).unwrap();
    let mut frame = stop_frame(&env);
    frame.source = AgentKind::new_unchecked("codex");
    frame.cwd = checkout.path().into();
    frame.payload = json!({"session_id": "bound-session"}).to_string();
    frame.env.insert("RIMZ_ISOLATION".into(), "scoped".into());
    frame.env.insert("RIMZ_AGENT_NAME".into(), "scout".into());
    frame
        .env
        .insert("CODEX_HOME".into(), home.path().display().to_string());
    let plan = rimz::sandbox::plan(&SandboxInputs {
        env: &frame.env,
        cwd: &frame.cwd,
        project_root: &env.project_root,
        worktree: Some(checkout.path()),
        checkout: None,
        add_dirs: &[],
        tmp_dir: &store.paths().temp_unit_dir(Some("scout")),
        skills_dir: &checkout.path().join("skills"),
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: Some(ProviderHome {
            source: home.path().into(),
            target: home.path().into(),
            file_binds: Vec::new(),
        }),
        provider_home_env_keys: &["CODEX_HOME"],
        default_home: None,
        skills: SkillInputs {
            kind: "codex",
            home: None,
            manual: rimz::agents::ManualSkill::Frontmatter,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    let bound: Vec<_> = plan
        .plan
        .mounts
        .iter()
        .filter_map(|mount| match mount {
            Mount::Bind { source, target }
            | Mount::RoBind { source, target }
            | Mount::RoBindTry { source, target }
                if source == target =>
            {
                Some(target)
            }
            _ => None,
        })
        .collect();
    frame.env.insert(
        rimz::config::Isolation::SCOPED_HOST_PATHS_ENV.into(),
        serde_json::to_string(&bound).unwrap(),
    );
    for (key, value) in plan.pins {
        match value {
            EnvPin::Set(value) => {
                frame.env.insert(key, value);
            }
            EnvPin::Unset => {
                frame.env.remove(&key);
            }
        }
    }
    #[cfg(target_os = "linux")]
    let barrier = {
        let path = store.runtime_paths().sock_dir.join("bound-apply.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        frame
            .env
            .insert("RIMZ_TEST_HOOK_APPLY".into(), path.display().to_string());
        listener
    };
    let (frame, _) = append_frame(&env, frame);
    let child = drain_command(&env).arg("--once").spawn().unwrap();
    #[cfg(target_os = "linux")]
    let mut child = child;
    #[cfg(target_os = "linux")]
    let actual_cwd = {
        let mut release = apply_barrier(
            &store,
            Some(&mut child),
            &barrier,
            "apply never reached its barrier",
        );
        let pid =
            nix::sys::socket::getsockopt(&release, nix::sys::socket::sockopt::PeerCredentials)
                .unwrap()
                .pid();
        let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).unwrap();
        release.write_all(&[1]).unwrap();
        cwd
    };
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    #[cfg(target_os = "linux")]
    assert_eq!(
        actual_cwd,
        env.project_root.canonicalize().unwrap(),
        "the resident apply worker must stay in the project root"
    );
    let observed = derived(&env, &frame.event_id)
        .into_iter()
        .find_map(|event| match event.kind() {
            EventKind::AgentLifecycle(payload) => match payload.observation.signal {
                LifecycleSignal::TurnEnded { errored, .. } => {
                    Some((errored, payload.observation.worktree_path.clone()))
                }
                _ => None,
            },
            _ => None,
        });
    assert_eq!(
        observed,
        Some((true, Some(checkout.path().display().to_string()))),
        "apply must decode from its host-bound home and keep the host-bound worktree as frame cwd"
    );
}

#[test]
fn sandbox_hook_nudges_the_host_and_maps_provider_paths_once() {
    use rimz::sandbox::{EnvPin, SandboxInputs, SkillInputs};

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let unit = store.paths().temp_unit_dir(Some("scout"));
    std::fs::create_dir_all(&unit).unwrap();
    let transcript = unit.join("transcript.jsonl");
    #[cfg(target_os = "linux")]
    let barrier = std::os::unix::net::UnixListener::bind(
        store.runtime_paths().sock_dir.join("apply-env.sock"),
    )
    .unwrap();
    std::fs::write(&transcript, format!("{}\n", json!({"timestamp": "2026-06-11T07:18:00.000Z", "type": "event_msg", "payload": {"type": "turn_error", "message": "You've hit your usage limit", "codexErrorInfo": "usageLimitExceeded"}}))).unwrap();
    let mut drainer = drain_command(&env)
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "1000")
        .env("UNDECLARED_TOKEN", "worker-only")
        .spawn()
        .unwrap();
    let lease = wait_for_readiness(
        &store,
        Some(&mut drainer),
        "host drainer did not bind",
        || {
            std::os::unix::net::UnixStream::connect(
                store.runtime_paths().hook_drainer_socket_path(),
            )
            .ok()
        },
    );
    let mut command = env.hook_command("codex");
    command
        .env("RIMZ_ISOLATION", "scoped")
        .env("RIMZ_AGENT_NAME", "scout")
        .env("TMPDIR", "/tmp")
        .env("CODEX_HOME", "/tmp/account")
        .env("RIMZ_BIN", env.project_root.join("must-not-spawn"));
    let captured = command
        .get_envs()
        .filter_map(|(key, value)| {
            value.map(|value| {
                (
                    key.to_str().unwrap().to_owned(),
                    value.to_str().unwrap().to_owned(),
                )
            })
        })
        .collect();
    let plan = rimz::sandbox::plan(&SandboxInputs {
        env: &captured,
        cwd: &env.project_root,
        project_root: &env.project_root,
        worktree: None,
        checkout: None,
        add_dirs: &[],
        tmp_dir: &unit,
        skills_dir: &unit,
        ssh_config_file: &env.home_root.join("missing-ssh-config"),
        ssh_config_copies_dir: &env.home_root.join("ssh-config-copies"),
        provider_home: None,
        provider_home_env_keys: &["CODEX_HOME"],
        default_home: None,
        skills: SkillInputs {
            kind: "codex",
            home: None,
            manual: rimz::agents::ManualSkill::Frontmatter,
            withheld: &[],
            callable: None,
            grant: None,
        },
        host_mnt_ns: None,
        host_relay: None,
    })
    .unwrap();
    let EnvPin::Set(pin) = &plan.pins[rimz::config::Isolation::SCOPED_HOST_PATHS_ENV] else {
        panic!("sandbox planner must pin its identity binds");
    };
    command.env(rimz::config::Isolation::SCOPED_HOST_PATHS_ENV, pin);
    #[cfg(target_os = "linux")]
    command.env(
        "RIMZ_TEST_HOOK_APPLY",
        store.runtime_paths().sock_dir.join("apply-env.sock"),
    );
    let output = env.spawn_payload(command, &json!({"hook_event_name": "Stop", "session_id": "sandbox-queued", "transcript_path": "/tmp/transcript.jsonl"}).to_string()).wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    #[cfg(target_os = "linux")]
    {
        let mut release = apply_barrier(
            &store,
            Some(&mut drainer),
            &barrier,
            "apply child did not reach its environment boundary",
        );
        let pid =
            nix::sys::socket::getsockopt(&release, nix::sys::socket::sockopt::PeerCredentials)
                .unwrap()
                .pid();
        assert_ne!(
            pid as u32,
            drainer.id(),
            "provider decode must run in a child"
        );
        let values = read_proc_environ(pid as u32);
        assert_ne!(
            values.get("TMPDIR").map(String::as_str),
            unit.to_str(),
            "worker process must not adopt the agent temp unit: {values:?}"
        );
        assert!(
            !values.contains_key("CODEX_HOME")
                && !values.contains_key("RIMZ_ISOLATION")
                && !values.contains_key("RIMZ_AGENT_NAME"),
            "worker process must not carry per-agent provider or isolation env: {values:?}"
        );
        assert!(
            !values.contains_key("UNDECLARED_TOKEN"),
            "worker process environment must be cleared to the room allowlist: {values:?}"
        );
        release.write_all(&[1]).unwrap();
    }
    env.drain_hooks();
    let observed = env
        .read_events()
        .into_iter()
        .find_map(|event| match event.kind() {
            EventKind::AgentLifecycle(payload)
                if payload
                    .observation
                    .agent_id
                    .as_ref()
                    .is_some_and(|id| id.as_str() == "sandbox-queued") =>
            {
                Some((
                    payload.observation.signal.clone(),
                    payload.observation.transcript_path.clone(),
                    event.ingress.clone(),
                ))
            }
            _ => None,
        })
        .unwrap();
    assert!(
        matches!(observed.0, LifecycleSignal::TurnEnded { errored: true, .. }),
        "apply must read the host-side transcript: {observed:?}"
    );
    assert_eq!(observed.1.as_deref(), transcript.to_str());
    assert!(observed.2.is_some());
    drop(lease);
    drainer.kill().unwrap();
    drainer.wait().unwrap();
}

#[test]
fn an_inflight_apply_child_keeps_the_election_locked_after_drainer_death() {
    let env = Env::new();
    env.record(&env.project_root);
    let (frame, _) = append_stop(&env);
    let (mut drainer, mut release) =
        paused_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_LOCKED_APPLY");
    drainer.kill().unwrap();
    drainer.wait().unwrap();
    let lock =
        WorkspaceLock::try_acquire(&env.store().runtime_paths().hook_drainer_lock()).unwrap();
    assert!(
        lock.is_none(),
        "the election must not admit a successor while the old apply child can still write"
    );
    release.write_all(&[1]).unwrap();
    drop(release);
    env.drain_hooks();
    assert_eq!(
        derived(&env, &frame.event_id)
            .iter()
            .filter(|event| matches!(event.kind(), EventKind::AgentLifecycle(_)))
            .count(),
        1
    );
}

fn lifecycle_count(env: &Env, id: &EventId) -> usize {
    derived(env, id)
        .iter()
        .filter(|event| matches!(event.kind(), EventKind::AgentLifecycle(_)))
        .count()
}

/// A drainer that stops at `failpoint` for every frame, with the listener its rendezvous reach.
fn barrier_drainer(
    env: &Env,
    failpoint: &str,
    extra: &[(&str, &str)],
) -> (std::process::Child, std::os::unix::net::UnixListener) {
    let barrier = env.store().runtime_paths().sock_dir.join("run-test.sock");
    let listener = std::os::unix::net::UnixListener::bind(&barrier).unwrap();
    let drainer = drain_command(env)
        .env(failpoint, &barrier)
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "100")
        .envs(extra.iter().copied())
        .stderr(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(env.store().paths().hook_drainer_log())
                .unwrap(),
        )
        .spawn()
        .unwrap();
    (drainer, listener)
}

/// Releases each later rendezvous on `listener` until `drainer` exits.
fn release_until_exit(
    env: &Env,
    drainer: &mut std::process::Child,
    listener: &std::os::unix::net::UnixListener,
) {
    listener.set_nonblocking(true).unwrap();
    let started = Instant::now();
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                let _ = stream.write_all(&[1]);
                continue;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("{error}"),
        }
        if let Some(status) = drainer.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            return;
        }
        assert!(
            started.elapsed() < READINESS_HANG_GUARD,
            "drainer did not exit; log: {:?}",
            std::fs::read_to_string(env.store().paths().hook_drainer_log())
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_later_frame_of_a_run_sees_a_run_created_after_its_child_started() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut observation = rimz::agents::AgentLifecycleObservation::new(
        Some("drain-session".into()),
        LifecycleSignal::Registered,
    );
    observation.worktree_path = Some(env.project_root.display().to_string());
    observation.runtime_owner = Some(rimz::store::runtime::process_owner(
        rimz::RuntimeOwnerKind::Agent,
        "drain-session",
        env.agent_owner_pid(),
    ));
    for signal in [
        LifecycleSignal::Registered,
        LifecycleSignal::TurnStarted { turn_id: None },
    ] {
        observation.signal = signal;
        store
            .append_agent_lifecycle(AgentLifecycleIntent {
                session_name: "rimz-test",
                agent_kind: AgentKind::new_unchecked("claude"),
                event_name: "fixture",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
    }
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "finish".into(),
        env.project_root.clone(),
    );
    run.agent_id = Some("drain-session".into());
    run.status = rimz::store::run::RunStatus::Running;
    let mut frame = stop_frame(&env);
    frame
        .env
        .insert("RIMZ_RUN_ID".into(), run.run_id.to_string());
    let (first, _) = append_frame(&env, frame.clone());
    frame.event_id = EventId::new();
    let (second, _) = append_frame(&env, frame);
    let (mut drainer, listener) = barrier_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY", &[]);
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "first frame");
    let child = rimz::proc::children(drainer.id());
    assert_eq!(child.len(), 1, "the run's child waits for its next frame");
    rimz::harness::run::create(store.paths(), &run).unwrap();
    release.write_all(&[1]).unwrap();
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "second frame");
    assert_eq!(
        rimz::proc::children(drainer.id()),
        child,
        "one child applies both frames"
    );
    release.write_all(&[1]).unwrap();
    release_until_exit(&env, &mut drainer, &listener);
    assert_eq!(
        rimz::harness::run::load(store.paths(), &run.run_id)
            .unwrap()
            .status,
        rimz::store::run::RunStatus::Completed,
        "the second frame must see the run committed after its child started"
    );
    assert_eq!(lifecycle_count(&env, &first.event_id), 1);
    assert_eq!(lifecycle_count(&env, &second.event_id), 1);
}

#[test]
fn a_later_frame_of_a_run_finds_a_peer_run_created_after_its_child_started() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let launched = |kind: &str, agent_id: &str, launched_by| {
        store
            .append_event(&rimz::store::event::EventEnvelope::agent_launched(
                env.workspace_id.clone(),
                "rimz-test",
                &AgentKind::new_unchecked(kind),
                rimz::store::event::AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: agent_id.into(),
                    launch_id: Some(format!("{agent_id}-launch").as_str().into()),
                    agent_name: agent_id.to_owned(),
                    agent_name_explicit: true,
                    launch: rimz::agents::LaunchParams {
                        launched_by,
                        ..Default::default()
                    },
                    state: rimz::store::event::AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(env.project_root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
    };
    launched("codex", "launcher", None);
    launched(
        "claude",
        "drain-session",
        Some(Box::new(rimz::agents::LaunchedBy {
            kind: AgentKind::new_unchecked("codex"),
            agent_id: "launcher-launch".into(),
        })),
    );
    let first = append_stop(&env).0;
    let second = append_stop(&env).0;
    let (mut drainer, listener) = barrier_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY", &[]);
    // The first frame listed the open runs and found none.
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "first frame");
    let child = rimz::proc::children(drainer.id());
    assert_eq!(child.len(), 1, "the run's child waits for its next frame");
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "finish".into(),
        env.project_root.clone(),
    );
    run.peer = Some(rimz::store::run::PeerRun {
        launch_id: "drain-session-launch".into(),
        opened_by: Vec::new(),
    });
    run.status = rimz::store::run::RunStatus::Running;
    rimz::harness::run::create(store.paths(), &run).unwrap();
    release.write_all(&[1]).unwrap();
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "second frame");
    assert_eq!(
        rimz::proc::children(drainer.id()),
        child,
        "one child applies both frames"
    );
    release.write_all(&[1]).unwrap();
    release_until_exit(&env, &mut drainer, &listener);
    let log = std::fs::read_to_string(store.paths().hook_drainer_log()).unwrap();
    assert_eq!(
        rimz::harness::run::load(store.paths(), &run.run_id)
            .unwrap()
            .status,
        rimz::store::run::RunStatus::Completed,
        "the second frame's open-run listing must see the run created after the first: {log}"
    );
    assert_eq!(lifecycle_count(&env, &first.event_id), 1, "{log}");
    assert_eq!(lifecycle_count(&env, &second.event_id), 1, "{log}");
}

#[test]
fn a_hung_second_frame_of_a_run_is_killed_and_the_next_frame_applied() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let frames: Vec<_> = (0..3).map(|_| append_stop(&env).0).collect();
    let (mut drainer, listener) = barrier_drainer(
        &env,
        "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY",
        &[("RIMZ_TEST_HOOK_APPLY_TIMEOUT_MS", APPLY_TIMEOUT_MS)],
    );
    // The drainer holds here after the first frame, outside any apply window.
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "first frame");
    let child = rimz::proc::children(drainer.id());
    assert_eq!(child.len(), 1, "the run's child waits for its next frame");
    signal(child[0], nix::sys::signal::Signal::SIGSTOP);
    release.write_all(&[1]).unwrap();
    release_until_exit(&env, &mut drainer, &listener);
    assert_eq!(
        rimz::proc::process_liveness(child[0], None),
        rimz::proc::ProcessLiveness::Dead,
        "hung child must be reaped"
    );
    let log = std::fs::read_to_string(store.paths().hook_drainer_log()).unwrap();
    assert!(
        log.contains("hook ingress apply failed") && log.contains("timed out"),
        "{log}"
    );
    assert_eq!(lifecycle_count(&env, &frames[0].event_id), 1);
    assert!(derived(&env, &frames[1].event_id).is_empty(), "{log}");
    assert_eq!(lifecycle_count(&env, &frames[2].event_id), 1, "{log}");
}

fn signal(pid: u32, signal: nix::sys::signal::Signal) {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), signal).unwrap();
}

/// An Antigravity `PreInvocation` frame of the Stop frames' environment, whose apply replies `{}`.
fn append_antigravity_pre_invocation(env: &Env) -> (HookIngress, u64) {
    let mut frame = stop_frame(env);
    frame.source = AgentKind::new_unchecked("antigravity");
    frame.event = Some("PreInvocation".into());
    frame.payload = json!({"conversationId": "antigravity-start", "invocationNum": 0}).to_string();
    append_frame(env, frame)
}

/// Asks the drainer for the reply to `frame` once it has applied through `through`.
fn request_reply(
    store: &rimz::Store,
    drainer: &mut std::process::Child,
    frame: &HookIngress,
    through: u64,
) -> std::os::unix::net::UnixStream {
    let mut request = drainer_connection(store, Some(drainer));
    request
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    writeln!(
        request,
        "{}",
        json!({"through": through, "reply_for": frame.event_id})
    )
    .unwrap();
    request
}

fn read_receipt(request: std::os::unix::net::UnixStream) -> Value {
    use std::io::BufRead as _;

    let mut line = String::new();
    std::io::BufReader::new(request)
        .read_line(&mut line)
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn a_run_child_killed_between_frames_costs_no_frame() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let first = append_stop(&env).0;
    let (replying, through) = append_antigravity_pre_invocation(&env);
    let last = append_stop(&env).0;
    let (mut drainer, listener) = barrier_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY", &[]);
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "first frame");
    let child = rimz::proc::children(drainer.id());
    assert_eq!(child.len(), 1, "the run's child waits for its next frame");
    let request = request_reply(&store, &mut drainer, &replying, through);
    signal(child[0], nix::sys::signal::Signal::SIGKILL);
    release.write_all(&[1]).unwrap();
    release_until_exit(&env, &mut drainer, &listener);
    let log = std::fs::read_to_string(store.paths().hook_drainer_log()).unwrap();
    for frame in [&first, &replying, &last] {
        assert_eq!(lifecycle_count(&env, &frame.event_id), 1, "{log}");
    }
    assert!(!log.contains("hook ingress apply failed"), "{log}");
    assert_eq!(
        read_receipt(request)["reply"],
        json!({}),
        "the retried frame's reply is served: {log}"
    );
}

#[test]
fn a_run_child_killed_after_its_append_is_replayed_once() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let first = append_stop(&env).0;
    let (replying, through) = append_antigravity_pre_invocation(&env);
    let last = append_stop(&env).0;
    let (mut drainer, listener) =
        barrier_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_LOCKED_APPLY", &[]);
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "first frame");
    let child = rimz::proc::children(drainer.id());
    assert_eq!(child.len(), 1, "{child:?}");
    let request = request_reply(&store, &mut drainer, &replying, through);
    release.write_all(&[1]).unwrap();
    let release = apply_barrier(&store, Some(&mut drainer), &listener, "second frame");
    assert_eq!(
        rimz::proc::children(drainer.id()),
        child,
        "one child applies both frames"
    );
    assert_eq!(lifecycle_count(&env, &replying.event_id), 1);
    signal(child[0], nix::sys::signal::Signal::SIGKILL);
    drop(release);
    release_until_exit(&env, &mut drainer, &listener);
    let log = std::fs::read_to_string(store.paths().hook_drainer_log()).unwrap();
    for frame in [&first, &replying, &last] {
        assert_eq!(lifecycle_count(&env, &frame.event_id), 1, "{log}");
    }
    assert!(
        !log.contains("hook ingress apply failed"),
        "the replay finishes the killed frame: {log}"
    );
    assert_eq!(
        read_receipt(request)["reply"],
        json!({}),
        "the replayed frame's reply is served: {log}"
    );
}

#[test]
fn a_stream_apply_error_reaches_the_drainer_log_and_the_retry_applies_the_frame() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut frame = stop_frame(&env);
    frame
        .env
        .insert("RIMZ_TEST_HOOK_APPLY_STREAM_FAIL".into(), "1".into());
    let (frame, _) = append_frame(&env, frame);
    let (mut drainer, listener) = barrier_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY", &[]);
    release_until_exit(&env, &mut drainer, &listener);
    let log = std::fs::read_to_string(store.paths().hook_drainer_log()).unwrap();
    assert!(
        log.contains(&format!(
            "hook apply stream failpoint refused frame {}",
            frame.event_id
        )),
        "the stream child's own error must reach the log: {log}"
    );
    assert!(!log.contains("hook ingress apply failed"), "{log}");
    assert_eq!(lifecycle_count(&env, &frame.event_id), 1, "{log}");
}

#[test]
fn a_resident_worker_survives_a_recreated_frame_cwd() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let cwd = env.project_root.join("recreated");
    std::fs::create_dir(&cwd).unwrap();
    let frames: Vec<_> = (0..2)
        .map(|_| {
            let mut frame = stop_frame(&env);
            frame.cwd = cwd.clone();
            append_frame(&env, frame).0
        })
        .collect();
    let (mut drainer, listener) = barrier_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY", &[]);
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "first frame");
    let worker = rimz::proc::children(drainer.id());
    assert_eq!(
        worker.len(),
        1,
        "one resident worker waits for the next frame"
    );
    std::fs::remove_dir(&cwd).unwrap();
    std::fs::create_dir(&cwd).unwrap();
    release.write_all(&[1]).unwrap();
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "second frame");
    assert_eq!(
        rimz::proc::children(drainer.id()),
        worker,
        "recreating a frame cwd must reuse the resident worker anchored at project root"
    );
    release.write_all(&[1]).unwrap();
    release_until_exit(&env, &mut drainer, &listener);
    for frame in &frames {
        assert_eq!(lifecycle_count(&env, &frame.event_id), 1);
    }
}

fn agent_stop_frame(env: &Env, agent: &str) -> HookIngress {
    let mut frame = stop_frame(env);
    frame.env.insert("RIMZ_AGENT_NAME".into(), agent.into());
    frame.payload = json!({
        "session_id": format!("drain-{agent}"),
        "last_assistant_message": "finished",
    })
    .to_string();
    frame
}

#[test]
fn an_idle_resident_worker_exits_and_frees_the_election_after_drainer_death() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    for agent in ["alpha", "beta", "alpha"] {
        append_frame(&env, agent_stop_frame(&env, agent));
    }
    let (mut drainer, listener) = barrier_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY", &[]);
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "first frame");
    release.write_all(&[1]).unwrap();
    let release = apply_barrier(&store, Some(&mut drainer), &listener, "second frame");
    let workers = rimz::proc::children(drainer.id());
    assert_eq!(
        workers.len(),
        1,
        "distinct agents must share one resident worker: {workers:?}"
    );
    drainer.kill().unwrap();
    drainer.wait().unwrap();
    drop(release);
    wait_for_readiness(&store, None, "an idle worker kept the election", || {
        WorkspaceLock::try_acquire(&store.runtime_paths().hook_drainer_lock())
            .unwrap()
            .filter(|_| {
                workers.iter().all(|&worker| {
                    rimz::proc::process_liveness(worker, None) == rimz::proc::ProcessLiveness::Dead
                })
            })
    });
}

#[test]
fn a_timed_out_apply_reaps_the_worker_and_the_next_frame_starts_fresh() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let frames =
        ["alpha", "beta", "alpha"].map(|agent| append_frame(&env, agent_stop_frame(&env, agent)).0);
    let (mut drainer, listener) = barrier_drainer(
        &env,
        "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY",
        &[("RIMZ_TEST_HOOK_APPLY_TIMEOUT_MS", APPLY_TIMEOUT_MS)],
    );
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "alpha frame");
    let first = rimz::proc::children(drainer.id());
    assert_eq!(first.len(), 1, "one worker waits for the next frame");
    signal(first[0], nix::sys::signal::Signal::SIGSTOP);
    release.write_all(&[1]).unwrap();
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "timed-out frame");
    assert_eq!(
        rimz::proc::children(drainer.id()),
        Vec::<u32>::new(),
        "a timed-out apply must reap the worker"
    );
    release.write_all(&[1]).unwrap();
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "next alpha frame");
    let next = rimz::proc::children(drainer.id());
    assert!(
        next.len() == 1 && next != first,
        "the frame after timeout must start a fresh worker: {first:?} then {next:?}"
    );
    release.write_all(&[1]).unwrap();
    release_until_exit(&env, &mut drainer, &listener);
    let log = std::fs::read_to_string(store.paths().hook_drainer_log()).unwrap();
    assert!(
        log.contains("hook ingress apply failed") && log.contains("timed out"),
        "{log}"
    );
    assert!(derived(&env, &frames[1].event_id).is_empty(), "{log}");
    for frame in [&frames[0], &frames[2]] {
        assert_eq!(lifecycle_count(&env, &frame.event_id), 1, "{log}");
    }
}

#[test]
fn a_stream_recovery_reaps_the_worker_and_the_next_frame_starts_fresh() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let alternate_root = env.runtime_root.join("alt");
    let alternate = rimz::RuntimePaths::for_state_under(store.paths(), &alternate_root);
    let alternate_stop = |agent| {
        let mut frame = agent_stop_frame(&env, agent);
        frame.event = Some("StopFailure".into());
        frame.payload = json!({
            "session_id": format!("drain-{agent}"),
            "error": "overloaded",
            "last_assistant_message": "API Error: Response stalled mid-stream. The response above may be incomplete."
        })
        .to_string();
        frame.env.insert(
            "XDG_RUNTIME_DIR".into(),
            alternate_root.display().to_string(),
        );
        frame
    };
    let mut failing = alternate_stop("gamma");
    failing
        .env
        .insert("RIMZ_TEST_HOOK_APPLY_STREAM_FAIL".into(), "1".into());
    let frames = [
        append_frame(&env, agent_stop_frame(&env, "alpha")).0,
        append_frame(&env, alternate_stop("beta")).0,
        append_frame(&env, failing).0,
        append_frame(&env, agent_stop_frame(&env, "alpha")).0,
    ];
    let (mut drainer, listener) = barrier_drainer(&env, "RIMZ_TEST_HOOK_DRAIN_AFTER_APPLY", &[]);
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "first frame");
    let first = rimz::proc::children(drainer.id());
    assert_eq!(first.len(), 1, "one worker waits for the next frame");
    release.write_all(&[1]).unwrap();
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "alternate runtime");
    assert_eq!(
        rimz::proc::children(drainer.id()),
        first,
        "a different runtime must reuse the resident worker"
    );
    release.write_all(&[1]).unwrap();
    let mut release = apply_barrier(&store, Some(&mut drainer), &listener, "recovered frame");
    assert_eq!(
        rimz::proc::children(drainer.id()),
        Vec::<u32>::new(),
        "recovery must leave no worker behind"
    );
    release.write_all(&[1]).unwrap();
    let mut release = apply_barrier(
        &store,
        Some(&mut drainer),
        &listener,
        "frame after recovery",
    );
    let next = rimz::proc::children(drainer.id());
    assert!(
        next.len() == 1 && next != first,
        "the frame after recovery must start a fresh worker: {first:?} then {next:?}"
    );
    release.write_all(&[1]).unwrap();
    release_until_exit(&env, &mut drainer, &listener);
    for frame in &frames {
        assert_eq!(lifecycle_count(&env, &frame.event_id), 1);
    }
    for session in ["drain-beta", "drain-gamma"] {
        let marker_class = |paths: &rimz::RuntimePaths| {
            rimz::store::agent_context::read_one(paths, "claude", session)
                .and_then(|record| record.context.turn_error.map(|marker| marker.class))
        };
        assert_eq!(
            marker_class(&alternate),
            Some(rimz::agents::TurnErrorClass::PausedOverloaded),
            "{session}: the marker belongs in the frame's runtime domain"
        );
        assert_eq!(
            marker_class(store.runtime_paths()),
            None,
            "{session}: the marker must not appear in the worker's runtime domain"
        );
    }
}

#[test]
fn nested_claude_burst_is_sampled_at_the_feed_and_unblocks_other_sessions() {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();

    let feed = |payload: &Value, extra_env: &[(&str, &str)]| {
        let mut command = env.hook_command("claude");
        command.env("RIMZ_TEST_HOOK_SAMPLE_WINDOW_MS", "60000");
        for (k, v) in extra_env {
            command.env(k, v);
        }
        let output = env
            .spawn_payload(command, &payload.to_string())
            .wait_with_output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };

    // Give the two agents distinct live PIDs and panes so RimZ tracks them as
    // separate agent rows rather than session rotation on one process.
    let peer_pid = std::process::id().to_string();
    assert_ne!(peer_pid, env.agent_owner_pid().to_string());
    let burster_env = [("RIMZ_AGENT_ID", "launch-burster"), ("ZELLIJ_PANE_ID", "1")];
    let peer_env = [
        ("RIMZ_AGENT_ID", "launch-peer"),
        ("RIMZ_AGENT_PID", peer_pid.as_str()),
        ("ZELLIJ_PANE_ID", "2"),
    ];

    // Hold the drainer lock and bind its socket so `hooks feed` queues without
    // spawning a drainer, letting us inspect the exact queued ingress frames.
    let lifetime = WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_lock()).unwrap();
    let socket =
        std::os::unix::net::UnixListener::bind(store.runtime_paths().hook_drainer_socket_path())
            .unwrap();

    // Start a peer agent's turn before the burst so its Stop settles a live row.
    feed(
        &json!({"hook_event_name": "SessionStart", "session_id": "peer"}),
        &peer_env,
    );

    let nested_read = |id: &str| {
        json!({
            "hook_event_name": "PostToolUse",
            "session_id": "burster",
            "tool_name": "Read",
            "tool_use_id": id,
            "tool_input": {"file_path": "/repo/src/lib.rs"},
            "tool_response": {"content": "fn main() {}"},
        })
    };

    // Five nested Read completions inside the window queue only the first.
    for i in 0..5 {
        feed(&nested_read(&format!("repl_{i}")), &burster_env);
    }
    let queued = ingress::read_from_offset(store.paths(), 0).unwrap().0;
    assert_eq!(
        queued.len(),
        2,
        "only peer SessionStart and the first nested Read inside the window are queued"
    );

    // A shed completion still prints a due deadline rung without queueing.
    let mut run = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        rimz::agents::PermissionMode::Auto,
        "task".into(),
        env.project_root.clone(),
    );
    run.status = rimz::store::run::RunStatus::Running;
    run.timeout = Some(Duration::from_secs(1800));
    run.warn = vec![Duration::from_secs(360), Duration::from_secs(180)];
    run.deadline_at = Some(Timestamp::now() + Duration::from_secs(299));
    rimz::harness::run::create(store.paths(), &run).unwrap();
    let shed_reply = feed(
        &nested_read("repl_rung"),
        &[
            ("RIMZ_AGENT_ID", "launch-burster"),
            ("ZELLIJ_PANE_ID", "1"),
            ("RIMZ_RUN_ID", run.run_id.as_str()),
        ],
    );
    let reply: Value = serde_json::from_slice(&shed_reply).expect("shed frame still prints rung");
    assert!(
        reply["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .starts_with("<system_reminder>\n4m of 30m left.")
    );
    assert_eq!(
        ingress::read_from_offset(store.paths(), 0).unwrap().0.len(),
        2,
        "deadline rung on a shed frame does not queue the frame"
    );

    // Another session's Stop fed during the burst sits right behind the single sampled frame.
    let peer_stop = json!({
        "hook_event_name": "Stop",
        "session_id": "peer",
        "last_assistant_message": "done",
    });
    feed(&peer_stop, &peer_env);
    let queued = ingress::read_from_offset(store.paths(), 0).unwrap().0;
    assert_eq!(queued.len(), 3);
    assert_eq!(queued[2].0.event.as_deref(), Some("Stop"));

    // A nested Bash completion with backgroundTaskId inside the window is classless:
    // it is queued and clears the session's sampler.
    let bg_bash = json!({
        "hook_event_name": "PostToolUse",
        "session_id": "burster",
        "tool_name": "Bash",
        "tool_use_id": "repl_bg",
        "tool_input": {"command": "sleep 30", "run_in_background": true},
        "tool_response": {"stdout": "", "backgroundTaskId": "bg-1"},
    });
    feed(&bg_bash, &burster_env);
    assert_eq!(
        ingress::read_from_offset(store.paths(), 0).unwrap().0.len(),
        4,
        "nested Bash with backgroundTaskId is queued"
    );

    // Release the mock drainer lock and remove its socket so `drain --once`
    // starts a real drainer cleanly.
    drop(socket);
    drop(lifetime);
    let _ = std::fs::remove_file(store.runtime_paths().hook_drainer_socket_path());
    let status = drain_command(&env).arg("--once").status().unwrap();
    assert!(status.success());

    let snapshot = env.store().snapshot_cached().unwrap();
    let burster = snapshot
        .agents
        .iter()
        .find(|a| a.agent_id.as_str() == "burster")
        .expect("burster row");
    assert_eq!(
        burster.tool_calls.get("Read").copied(),
        Some(1),
        "sampled Read burst applied count is 1"
    );
    assert_eq!(
        burster.tool_calls.get("Bash").copied(),
        Some(1),
        "background Bash was applied"
    );
    let peer = snapshot
        .agents
        .iter()
        .find(|a| a.agent_id.as_str() == "peer")
        .expect("peer row");
    assert_eq!(peer.status, rimz::agents::AgentStatus::Success);

    // Prime the Read class again, then feed a PermissionRequest (classless) and
    // verify the very next nested Read completion is queued and clears the wait.
    feed(&nested_read("repl_after_drain"), &burster_env);
    let perm = json!({
        "hook_event_name": "PermissionRequest",
        "session_id": "burster",
        "tool_name": "Bash",
    });
    feed(&perm, &burster_env);
    let status = drain_command(&env).arg("--once").status().unwrap();
    assert!(status.success());
    let snapshot = env.store().snapshot_cached().unwrap();
    let waiting = snapshot
        .agents
        .iter()
        .find(|a| a.agent_id.as_str() == "burster")
        .unwrap();
    assert_eq!(waiting.status, rimz::agents::AgentStatus::Waiting);

    feed(&nested_read("repl_clears_wait"), &burster_env);
    let status = drain_command(&env).arg("--once").status().unwrap();
    assert!(status.success());
    let snapshot = env.store().snapshot_cached().unwrap();
    let resumed = snapshot
        .agents
        .iter()
        .find(|a| a.agent_id.as_str() == "burster")
        .unwrap();
    assert_eq!(
        resumed.status,
        rimz::agents::AgentStatus::Running,
        "first nested completion after PermissionRequest clears the wait"
    );
}

#[cfg(target_os = "linux")]
fn read_proc_environ(pid: u32) -> BTreeMap<String, String> {
    let raw = std::fs::read(format!("/proc/{pid}/environ")).unwrap();
    raw.split(|byte| *byte == 0)
        .filter_map(|entry| {
            let text = std::str::from_utf8(entry).ok()?;
            let (key, value) = text.split_once('=')?;
            Some((key.to_owned(), value.to_owned()))
        })
        .collect()
}

#[cfg(target_os = "linux")]
struct ResumeOnDrop {
    pid: u32,
    armed: bool,
}

#[cfg(target_os = "linux")]
impl ResumeOnDrop {
    fn stop(pid: u32) -> Self {
        signal(pid, nix::sys::signal::Signal::SIGSTOP);
        Self { pid, armed: true }
    }

    fn resume(mut self) {
        self.armed = false;
        signal(self.pid, nix::sys::signal::Signal::SIGCONT);
    }
}

#[cfg(target_os = "linux")]
impl Drop for ResumeOnDrop {
    fn drop(&mut self) {
        if self.armed {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(self.pid as i32),
                nix::sys::signal::Signal::SIGCONT,
            );
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(self.pid as i32),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}

#[test]
fn lease_and_control_requests_answer_while_worker_is_mid_frame() {
    use std::io::{BufRead as _, BufReader};
    use std::os::unix::net::UnixListener;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut drainer = drain_command(&env).spawn().unwrap();
    let _ready = drainer_connection(&store, Some(&mut drainer));
    let (first, first_through) = append_antigravity_pre_invocation(&env);
    let first_receipt =
        rimz::hook_drain::drain_through(&store, first_through, None, Duration::from_secs(5))
            .unwrap();
    assert!(first_receipt.applied >= first_through);

    let barrier_path = store.runtime_paths().sock_dir.join("mid-frame-apply.sock");
    let barrier = UnixListener::bind(&barrier_path).unwrap();
    let mut inflight = stop_frame(&env);
    inflight.env.insert(
        "RIMZ_TEST_HOOK_APPLY".into(),
        barrier_path.display().to_string(),
    );
    let (inflight, inflight_through) = append_frame(&env, inflight);
    let waiter = request_reply(&store, &mut drainer, &inflight, inflight_through);
    let mut release = apply_barrier(&store, Some(&mut drainer), &barrier, "mid-frame barrier");

    let lease = rimz::hook_drain::DrainerLease::acquire(&store, Duration::from_secs(2))
        .expect("lease must be answered while worker is mid-frame");

    let cached_receipt = rimz::hook_drain::drain_through(
        &store,
        first_through,
        Some(first.event_id),
        Duration::from_secs(2),
    )
    .expect("cached reply for completed frame must answer while worker is mid-frame");
    assert_eq!(cached_receipt.reply, Some(json!({})));

    let mut stop_conn = drainer_connection(&store, Some(&mut drainer));
    stop_conn
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(stop_conn, "{}", json!({"through": 0, "stop": true})).unwrap();
    let mut stop_line = String::new();
    BufReader::new(stop_conn)
        .read_line(&mut stop_line)
        .expect("stop control request must be answered while worker is mid-frame");
    assert!(
        !stop_line.is_empty(),
        "stop control request must receive a receipt mid-frame"
    );
    assert!(
        drainer.try_wait().unwrap().is_none(),
        "drainer must finish its in-flight frame before exiting"
    );

    release.write_all(&[1]).unwrap();
    let inflight_receipt = read_receipt(waiter);
    assert!(inflight_receipt["applied"].as_u64().unwrap() >= inflight_through);
    assert!(
        drainer_stops(&mut drainer),
        "drainer must exit after in-flight frame"
    );
    drop(lease);
    assert_eq!(lifecycle_count(&env, &inflight.event_id), 1);
}

#[test]
#[cfg(target_os = "linux")]
fn resident_worker_idles_out_under_a_lease_and_restarts_on_next_frame() {
    use std::os::unix::net::UnixListener;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut drainer = drain_command(&env)
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "400")
        .spawn()
        .unwrap();
    let drainer_pid = drainer.id();
    let mut lease = rimz::hook_drain::DrainerLease::acquire(&store, Duration::from_secs(5))
        .expect("lease must attach to running drainer");

    let run_with_barrier = |drainer: &mut std::process::Child, name: &str| {
        let barrier_path = store.runtime_paths().sock_dir.join(format!("{name}.sock"));
        let barrier = UnixListener::bind(&barrier_path).unwrap();
        let mut frame = stop_frame(&env);
        frame.env.insert(
            "RIMZ_TEST_HOOK_APPLY".into(),
            barrier_path.display().to_string(),
        );
        let (frame, through) = append_frame(&env, frame);
        let waiter = request_reply(&store, drainer, &frame, through);
        let mut release = apply_barrier(&store, Some(drainer), &barrier, name);
        let pid = nix::sys::socket::getsockopt(&release, nix::sys::socket::sockopt::PeerCredentials)
            .unwrap()
            .pid() as u32;
        release.write_all(&[1]).unwrap();
        let _ = read_receipt(waiter);
        (frame, pid)
    };

    let (first, first_pid) = run_with_barrier(&mut drainer, "idle-worker-1");

    wait_for_readiness(
        &store,
        Some(&mut drainer),
        "resident worker never idled out under lease",
        || {
            (rimz::proc::process_liveness(first_pid, None) == rimz::proc::ProcessLiveness::Dead
                && rimz::proc::children(drainer_pid).is_empty())
            .then_some(())
        },
    );
    assert!(
        drainer.try_wait().unwrap().is_none(),
        "drainer must stay alive while lease is held"
    );
    assert_eq!(
        lease.refresh().unwrap(),
        rimz::harness::drainer_outage::LeaseRefresh::Healthy,
        "lease must stay healthy across worker idle close"
    );

    let (second, second_pid) = run_with_barrier(&mut drainer, "idle-worker-2");
    assert_ne!(
        second_pid, first_pid,
        "next frame after idle close must start a fresh worker"
    );

    drop(lease);
    assert!(drainer_stops(&mut drainer));
    assert_eq!(lifecycle_count(&env, &first.event_id), 1);
    assert_eq!(lifecycle_count(&env, &second.event_id), 1);
}

#[test]
#[cfg(target_os = "linux")]
fn socket_refuses_connections_before_slow_worker_is_reaped() {
    use std::os::unix::net::{UnixListener, UnixStream};

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut drainer = drain_command(&env).spawn().unwrap();
    let _lease = rimz::hook_drain::DrainerLease::acquire(&store, Duration::from_secs(5)).unwrap();

    let run_with_barrier = |drainer: &mut std::process::Child, name: &str| {
        let barrier_path = store.runtime_paths().sock_dir.join(format!("{name}.sock"));
        let barrier = UnixListener::bind(&barrier_path).unwrap();
        let mut frame = stop_frame(&env);
        frame.env.insert(
            "RIMZ_TEST_HOOK_APPLY".into(),
            barrier_path.display().to_string(),
        );
        let (frame, through) = append_frame(&env, frame);
        let waiter = request_reply(&store, drainer, &frame, through);
        let mut release = apply_barrier(&store, Some(drainer), &barrier, name);
        let pid = nix::sys::socket::getsockopt(&release, nix::sys::socket::sockopt::PeerCredentials)
            .unwrap()
            .pid() as u32;
        release.write_all(&[1]).unwrap();
        let _ = read_receipt(waiter);
        pid
    };

    let first_pid = run_with_barrier(&mut drainer, "slow-reap-1");
    let worker_pid = run_with_barrier(&mut drainer, "slow-reap-2");
    assert_eq!(
        worker_pid, first_pid,
        "resident worker must remain alive across drain calls"
    );

    let stopped = ResumeOnDrop::stop(worker_pid);
    let mut stop_conn = drainer_connection(&store, Some(&mut drainer));
    writeln!(stop_conn, "{}", json!({"through": 0, "stop": true})).unwrap();
    drop(stop_conn);

    let socket = store.runtime_paths().hook_drainer_socket_path();
    wait_for_readiness(
        &store,
        Some(&mut drainer),
        "drainer socket kept accepting while slow worker waited to be reaped",
        || UnixStream::connect(&socket).is_err().then_some(()),
    );
    assert!(
        UnixStream::connect(&socket).is_err(),
        "socket must refuse connections before worker reap"
    );
    assert!(
        drainer.try_wait().unwrap().is_none(),
        "drainer must still be reaping the stopped worker"
    );
    assert_eq!(
        rimz::proc::process_liveness(worker_pid, None),
        rimz::proc::ProcessLiveness::Live,
        "worker must still be alive before resume"
    );
    assert!(
        WorkspaceLock::try_acquire(&store.runtime_paths().hook_drainer_lock())
            .unwrap()
            .is_none(),
        "lifetime lock must stay held until worker is reaped"
    );

    stopped.resume();
    assert!(
        drainer_stops(&mut drainer),
        "drainer must exit after worker resumes"
    );
    assert_eq!(
        rimz::proc::process_liveness(worker_pid, None),
        rimz::proc::ProcessLiveness::Dead
    );
    assert!(
        WorkspaceLock::try_acquire(&store.runtime_paths().hook_drainer_lock())
            .unwrap()
            .is_some(),
        "lifetime lock must release after worker reap"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn drainer_and_worker_start_from_room_allowlist_without_caller_identity_or_provider_vars() {
    use std::os::unix::net::UnixListener;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let barrier_path = store.runtime_paths().sock_dir.join("allowlist.sock");
    let barrier = UnixListener::bind(&barrier_path).unwrap();

    let forbidden = [
        ("RIMZ_AGENT_ID", "agent-secret-id"),
        ("RIMZ_AGENT_NAME", "scout"),
        ("RIMZ_AGENT_KIND", "claude"),
        ("RIMZ_RUN_ID", "run-123"),
        ("RIMZ_WORKTREE_PATH", "/tmp/caller-wt"),
        ("RIMZ_ISOLATION", "host"),
        ("TMUX", "/tmp/tmux-1000/default,1,0"),
        ("TMUX_PANE", "%99"),
        ("ZELLIJ", "0"),
        ("ZELLIJ_SESSION_NAME", "room-session"),
        ("ZELLIJ_PANE_ID", "42"),
        ("ZELLIJ_SOCKET_DIR", "/tmp/zellij-sock"),
        ("CLAUDE_CONFIG_DIR", "/tmp/claude-account"),
        ("CODEX_HOME", "/tmp/codex-account"),
        ("PI_AGENT_DIR", "/tmp/pi-account"),
        ("XDG_CONFIG_HOME", "/tmp/xdg-config-account"),
        ("UNDECLARED_CALLER_VAR", "must-not-leak"),
    ];

    let mut feed = env.hook_command("claude");
    feed.env("RIMZ_TEST_HOOK_APPLY", &barrier_path);
    for (key, value) in forbidden {
        feed.env(key, value);
    }
    let output = env
        .spawn_payload(
            feed,
            &json!({"hook_event_name": "Stop", "session_id": "allowlist-session"}).to_string(),
        )
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    let mut release = apply_barrier(&store, None, &barrier, "worker barrier");
    let worker_pid =
        nix::sys::socket::getsockopt(&release, nix::sys::socket::sockopt::PeerCredentials)
            .unwrap()
            .pid() as u32;
    let drainer_conn = drainer_connection(&store, None);
    let drainer_pid =
        nix::sys::socket::getsockopt(&drainer_conn, nix::sys::socket::sockopt::PeerCredentials)
            .unwrap()
            .pid() as u32;
    drop(drainer_conn);

    let drainer_env = read_proc_environ(drainer_pid);
    let worker_env = read_proc_environ(worker_pid);
    release.write_all(&[1]).unwrap();
    store.reset_records(true).unwrap();

    for (key, _) in forbidden {
        assert!(
            !drainer_env.contains_key(key),
            "drainer must not inherit {key}: {drainer_env:?}"
        );
        assert!(
            !worker_env.contains_key(key),
            "worker must not inherit {key}: {worker_env:?}"
        );
    }
    assert!(
        !drainer_env.contains_key("RIMZ_TEST_HOOK_APPLY")
            && !worker_env.contains_key("RIMZ_TEST_HOOK_APPLY"),
        "frame-only test barrier var must not enter drainer or worker process env"
    );
    assert!(
        !worker_env.contains_key("RIMZ_WORKSPACE_ID")
            && !worker_env.contains_key("RIMZ_PROJECT_ROOT"),
        "worker must not carry drainer workspace pin in process env: {worker_env:?}"
    );
    assert_eq!(
        worker_env.get("RIMZ_HOST_MNT_NS"),
        rimz::config::Isolation::current_mount_namespace().as_ref(),
        "worker must carry host mount namespace stamp: {worker_env:?}"
    );
    assert!(
        drainer_env.contains_key("RIMZ_HOME") && worker_env.contains_key("RIMZ_HOME"),
        "both drainer and worker must retain room RIMZ_HOME"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn stop_with_a_resident_worker_lets_a_successor_start() {
    use std::os::unix::net::UnixListener;

    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    let mut first = drain_command(&env).spawn().unwrap();
    let _lease = rimz::hook_drain::DrainerLease::acquire(&store, Duration::from_secs(5)).unwrap();

    let run_with_barrier = |drainer: &mut std::process::Child, name: &str| {
        let barrier_path = store.runtime_paths().sock_dir.join(format!("{name}.sock"));
        let barrier = UnixListener::bind(&barrier_path).unwrap();
        let mut frame = stop_frame(&env);
        frame.env.insert(
            "RIMZ_TEST_HOOK_APPLY".into(),
            barrier_path.display().to_string(),
        );
        let (frame, through) = append_frame(&env, frame);
        let waiter = request_reply(&store, drainer, &frame, through);
        let mut release = apply_barrier(&store, Some(drainer), &barrier, name);
        let pid = nix::sys::socket::getsockopt(&release, nix::sys::socket::sockopt::PeerCredentials)
            .unwrap()
            .pid() as u32;
        release.write_all(&[1]).unwrap();
        let _ = read_receipt(waiter);
        (frame, pid)
    };

    let (frame_1, pid_1) = run_with_barrier(&mut first, "stop-resident-1");
    let (frame_2, pid_2) = run_with_barrier(&mut first, "stop-resident-2");
    assert_eq!(
        pid_2, pid_1,
        "resident worker must survive across drain calls before stop"
    );
    assert_eq!(lifecycle_count(&env, &frame_1.event_id), 1);
    assert_eq!(lifecycle_count(&env, &frame_2.event_id), 1);

    store.reset_records(true).unwrap();
    assert!(
        drainer_stops(&mut first),
        "stop must exit drainer even with resident worker holding lifetime lock"
    );
    assert_eq!(
        rimz::proc::process_liveness(pid_1, None),
        rimz::proc::ProcessLiveness::Dead,
        "resident worker must exit on stop"
    );

    let mut hook = env.hook_command("claude");
    hook.args(["--event", "Stop"])
        .env("RIMZ_WORKSPACE_ID", env.workspace_id.as_str())
        .env("RIMZ_PROJECT_ROOT", &env.project_root);
    let output = env
        .spawn_payload(hook, &stop_frame(&env).payload)
        .wait_with_output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let _successor =
        rimz::hook_drain::DrainerLease::acquire(&store, Duration::from_secs(30)).unwrap();
    let (frame_3, through_3) = append_stop(&env);
    rimz::hook_drain::drain_through(&store, through_3, None, Duration::from_secs(5)).unwrap();
    assert_eq!(lifecycle_count(&env, &frame_3.event_id), 1);
    store.reset_records(true).unwrap();
}
