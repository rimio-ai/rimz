use super::*;

#[test]
fn managed_layouts_resolve_in_priority_order() {
    let home = tempfile::tempdir().expect("tempdir");
    let paths = [
        "packages/app-server-daemon/current/bin/codex",
        "packages/app-server-daemon/current/codex",
        "packages/standalone/current/bin/codex",
        "packages/standalone/current/codex",
    ];
    for path in paths.into_iter().rev() {
        let bin = home.path().join(path);
        std::fs::create_dir_all(bin.parent().expect("parent")).expect("mkdir");
        std::fs::write(&bin, b"").expect("binary");
        assert_eq!(managed_bin_under(home.path()), Some(bin), "{path}");
    }
}

#[test]
fn dedicated_only_install_is_ready() {
    let home = tempfile::tempdir().expect("tempdir");
    let bin = home
        .path()
        .join("packages/app-server-daemon/current/bin/codex");
    std::fs::create_dir_all(bin.parent().expect("parent")).expect("mkdir");
    std::fs::write(bin, b"").expect("binary");
    let env = BTreeMap::from([("CODEX_HOME".into(), home.path().display().to_string())]);
    assert!(matches!(
        readiness(true, &env),
        crate::agents::runtime_control::RuntimeControlReadiness::Ready { .. }
    ));
}

#[test]
fn updater_only_records_do_not_name_a_writer() {
    for name in ["daemon-updater.pid", "app-server-updater.pid"] {
        let home = tempfile::tempdir().expect("tempdir");
        let state = home.path().join("app-server-daemon");
        std::fs::create_dir_all(&state).expect("mkdir");
        let pid = std::process::id();
        std::fs::write(
            state.join(name),
            serde_json::json!({"pid": pid, "processStartTime": start_time(pid)}).to_string(),
        )
        .expect("record");
        assert!(!app_server_runs_under(home.path()));
    }
}

#[test]
fn dedicated_writer_is_not_clear() {
    let home = tempfile::tempdir().expect("tempdir");
    let pid = std::process::id();
    write_app_record(home.path(), &native_record(pid));
    std::fs::rename(
        home.path().join("app-server-daemon/app-server.pid"),
        home.path().join("app-server-daemon/daemon.pid"),
    )
    .expect("rename");
    assert!(app_server_runs_under(home.path()));
    let env = BTreeMap::from([
        ("CODEX_HOME".into(), home.path().display().to_string()),
        ("RIMZ_TEST_CODEX_LOADED_THREADS_MS".into(), "30000".into()),
    ]);
    assert_eq!(writes_history(&env), DaemonSessions::Unknown);
    let _daemon = StandInDaemon::serve(home.path(), serde_json::json!({"data": ["thread"]}));
    assert_eq!(
        writes_history(&env),
        DaemonSessions::Live(NonZeroUsize::new(1).expect("one"))
    );
}

#[test]
fn pending_restore_refuses_without_opening_socket() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = home.path().join("app-server-daemon");
    std::fs::create_dir_all(&state).expect("mkdir");
    std::fs::write(state.join("loaded-threads.json"), b"{}").expect("handoff");
    let daemon = StandInDaemon::serve(home.path(), serde_json::json!({"data": []}));
    let timeout = super::super::loaded_threads_timeout(&BTreeMap::new());
    let sessions_under = |home: &Path| sessions_under(home, timeout);
    assert_eq!(sessions_under(home.path()), DaemonSessions::Unknown);
    write_app_record(
        home.path(),
        r#"{"pid":4294967295,"processStartTime":"dead"}"#,
    );
    assert_eq!(sessions_under(home.path()), DaemonSessions::Unknown);
    assert_eq!(daemon.connections(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn native_pid_identity_takes_precedence_and_accepts_alias() {
    let pid = std::process::id();
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").expect("boot id");
    let ticks = crate::proc::stat_metrics(pid).expect("stat").start_ticks;
    for key in ["processIdentity", "linuxProcessIdentity"] {
        let record: PidRecord = serde_json::from_value(serde_json::json!({"pid": pid, "processStartTime": "garbage", key: {"bootId": boot.trim(), "startTicks": ticks}})).expect("record");
        assert!(pid_record_matches(&record), "{key}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn native_pid_identity_mismatch_is_final() {
    let pid = std::process::id();
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").expect("boot id");
    let ticks = crate::proc::stat_metrics(pid).expect("stat").start_ticks;
    for identity in [
        serde_json::json!({"bootId": boot.trim(), "startTicks": ticks + 1}),
        serde_json::json!({"bootId": "wrong", "startTicks": ticks}),
    ] {
        let record: PidRecord = serde_json::from_value(serde_json::json!({"pid": pid, "processStartTime": start_time(pid), "processIdentity": identity})).expect("record");
        assert!(!pid_record_matches(&record));
    }
}

#[test]
fn unfamiliar_pid_identity_falls_back_to_text() {
    let home = tempfile::tempdir().expect("tempdir");
    let path = home.path().join("record");
    let pid = std::process::id();
    for identity in [
        serde_json::json!({"bootSessionUuid": "mac", "uniqueId": 1}),
        serde_json::json!({"future": true}),
    ] {
        std::fs::write(&path, serde_json::json!({"pid": pid, "processStartTime": start_time(pid), "processIdentity": identity, "executableIdentity": {}}).to_string()).expect("write");
        assert!(pid_record_matches(
            &read_pid_record(&path).expect("readable").expect("record")
        ));
    }
}

#[test]
fn updater_restore_release_argv_is_recognised() {
    let home = Path::new("/home/u/.codex");
    let mut argv: Vec<OsString> = [
        "/home/u/.codex/packages/standalone/current/codex",
        "app-server",
        "daemon",
        "pid-update-loop",
        "--restore-release",
        "release",
    ]
    .map(OsString::from)
    .into();
    assert!(updater_argv(home, &argv));
    argv.pop();
    assert!(!updater_argv(home, &argv));
    argv[4] = "--other".into();
    assert!(!updater_argv(home, &argv));
    argv.push("release".into());
    assert!(!updater_argv(home, &argv));
}

#[cfg(unix)]
#[test]
fn dedicated_updater_can_recover() {
    let home = Path::new("/home/u/.codex");
    let mut snapshot = stale_snapshot(home);
    snapshot.updater_exe = home.join("packages/app-server-daemon/releases/0.162/bin/codex");
    snapshot.updater_argv[0] = snapshot.updater_exe.clone().into_os_string();
    assert_eq!(
        stale_updater_pid(home, &pid_record(42), &pid_record(41), &snapshot),
        Some(41)
    );
    assert!(!managed_executable(
        home,
        &home.join("packages/app-server-daemon/releases/other")
    ));
    assert!(!managed_executable(home, Path::new("/tmp/codex")));
}

#[cfg(unix)]
#[test]
fn managed_executable_accepts_resolved_paths_behind_a_symlinked_home() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let real = root.join("real");
    let other = root.join("other");
    let standalone_dir = real.join("packages/standalone/releases/1");
    let dedicated_dir = real.join("packages/app-server-daemon/releases/1");
    let other_dir = other.join("packages/standalone/releases/1");
    std::fs::create_dir_all(&standalone_dir).expect("mkdir standalone");
    std::fs::create_dir_all(&dedicated_dir).expect("mkdir dedicated");
    std::fs::create_dir_all(&other_dir).expect("mkdir other");
    let link = root.join("link");
    symlink(&real, &link).expect("symlink");

    let resolved_standalone = standalone_dir.join("codex");
    let resolved_dedicated = dedicated_dir.join("codex");
    let linked_standalone = link.join("packages/standalone/releases/1/codex");
    assert!(managed_executable(&link, &resolved_standalone));
    assert!(managed_executable(&link, &resolved_dedicated));
    assert!(managed_executable(&link, &linked_standalone));
    assert!(!managed_executable(&link, &other_dir.join("codex")));

    let mut snapshot = stale_snapshot(&link);
    snapshot.updater_exe = resolved_standalone;
    snapshot.updater_argv[0] = linked_standalone.into_os_string();
    assert_eq!(
        stale_updater_pid(&link, &pid_record(42), &pid_record(41), &snapshot),
        Some(41)
    );
}

#[test]
fn updater_skew_compares_release_not_launcher() {
    let root = Path::new("/home/u/.codex/packages/app-server-daemon/releases");
    let launcher = root.join("0.162/bin/codex");
    let bundle = root.join("0.162/CodexCLI.app/Contents/MacOS/codex");
    let binary = PathBuf::from("packages/app-server-daemon/current/bin/codex");
    assert_eq!(
        classify_updater_skew(42, bundle.clone(), launcher.clone(), false, binary.clone()),
        None
    );
    assert!(classify_updater_skew(42, bundle.clone(), launcher, true, binary.clone()).is_some());
    assert!(
        classify_updater_skew(42, bundle, root.join("0.163/bin/codex"), false, binary).is_some()
    );
}

#[test]
fn dedicated_updater_guidance_uses_dedicated_binary() {
    let skew = UpdaterSkew {
        updater_pid: 42,
        updater_exe: "/home/u/.codex/packages/app-server-daemon/releases/old/bin/codex".into(),
        managed_exe: "/home/u/.codex/packages/app-server-daemon/releases/new/bin/codex".into(),
        updater_exe_deleted: false,
        managed_bin_relative: "packages/app-server-daemon/current/bin/codex".into(),
    };
    insta::assert_snapshot!(skew.to_string(), @r###"
    Codex remote-control updater version skew:
    updater pid: 42
    updater exe: /home/u/.codex/packages/app-server-daemon/releases/old/bin/codex
    managed exe: /home/u/.codex/packages/app-server-daemon/releases/new/bin/codex
    The next successful hourly updater pass will restart the shared app-server, then replace the updater with the managed binary. This should clear the skew automatically, but it disconnects every daemon-backed Codex session.

    To choose the timing, run one provider-owned bootstrap while no valuable Codex turns are running:
        cd ~; "${CODEX_HOME:-$HOME/.codex}/packages/app-server-daemon/current/bin/codex" app-server daemon bootstrap --remote-control
    This restarts both provider processes and disconnects daemon-backed Codex sessions once; resume them afterwards. A `remote-control stop` / `start` pair restarts only the app-server and does not clear updater skew.
    "###);
}

#[test]
fn standalone_bin_resolves_only_when_install_exists() {
    let home = tempfile::tempdir().expect("tempdir");
    assert!(managed_bin_under(home.path()).is_none());

    let bin = home
        .path()
        .join("packages")
        .join("standalone")
        .join("current")
        .join("codex");
    std::fs::create_dir_all(bin.parent().expect("parent")).expect("mkdir");
    std::fs::write(&bin, b"#!/bin/sh\n").expect("write");
    assert_eq!(managed_bin_under(home.path()), Some(bin));
}

#[test]
fn missing_standalone_guidance_uses_official_install_command() {
    let issue = managed_missing_guidance();
    assert!(issue.contains("managed Codex install is missing"));
    assert!(issue.contains("$CODEX_HOME/packages/app-server-daemon/current/bin/codex"));
    assert!(issue.contains("packages/standalone"));
    assert!(issue.contains(INSTALL_COMMAND));
    assert!(issue.contains("[remote_control] codex"));
}

#[test]
fn updater_skew_guidance_names_auto_refresh_and_provider_bootstrap() {
    let skew = UpdaterSkew {
        updater_pid: 1_643_110,
        updater_exe: "/home/u/.codex/packages/standalone/releases/0.144.4/bin/codex".into(),
        managed_exe: "/home/u/.codex/packages/standalone/releases/0.144.5/bin/codex".into(),
        updater_exe_deleted: false,
        managed_bin_relative: "packages/standalone/current/codex".into(),
    };

    insta::assert_snapshot!(skew.to_string(), @r###"
    Codex remote-control updater version skew:
    updater pid: 1643110
    updater exe: /home/u/.codex/packages/standalone/releases/0.144.4/bin/codex
    managed exe: /home/u/.codex/packages/standalone/releases/0.144.5/bin/codex
    The next successful hourly updater pass will restart the shared app-server, then replace the updater with the managed binary. This should clear the skew automatically, but it disconnects every daemon-backed Codex session.

    To choose the timing, run one provider-owned bootstrap while no valuable Codex turns are running:
        cd ~; "${CODEX_HOME:-$HOME/.codex}/packages/standalone/current/codex" app-server daemon bootstrap --remote-control
    This restarts both provider processes and disconnects daemon-backed Codex sessions once; resume them afterwards. A `remote-control stop` / `start` pair restarts only the app-server and does not clear updater skew.
    "###);
}

#[test]
fn updater_skew_recycle_expands_the_managed_home_without_path_lookup() {
    assert_eq!(
        recycle_command(Path::new("packages/standalone/current/codex")),
        "cd ~; \"${CODEX_HOME:-$HOME/.codex}/packages/standalone/current/codex\" app-server daemon bootstrap --remote-control"
    );
}

#[cfg(unix)]
#[test]
fn ensure_requires_toggle_and_managed_install() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().expect("tempdir");
    let env = BTreeMap::from([("CODEX_HOME".into(), home.path().display().to_string())]);
    let before = crate::proc::testkit::spawn_count();
    ensure(false, &env);
    ensure(true, &env);
    assert_eq!(crate::proc::testkit::spawn_count(), before);

    let bin = home
        .path()
        .join("packages/app-server-daemon/current/bin/codex");
    let marker = home.path().join("ensured");
    std::fs::create_dir_all(bin.parent().expect("parent")).expect("mkdir");
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" > '{}.tmp' && mv '{}.tmp' '{}'\n",
            marker.display(),
            marker.display(),
            marker.display(),
        ),
    )
    .expect("binary");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    ensure(false, &env);
    assert_eq!(crate::proc::testkit::spawn_count(), before);

    ensure(true, &env);
    assert!(crate::proc::testkit::spawn_count() > before);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "enabled ensure did not run stub");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        std::fs::read_to_string(&marker).expect("read marker"),
        "remote-control start\n"
    );
}

#[test]
fn updater_skew_requires_different_or_deleted_executable_identities() {
    let temp = tempfile::tempdir().expect("tempdir");
    let managed = temp.path().join("managed-codex");
    let updater = temp.path().join("old-codex");
    std::fs::write(&managed, b"managed").expect("write managed executable");
    std::fs::write(&updater, b"old").expect("write updater executable");
    let managed = std::fs::canonicalize(managed).expect("canonical managed executable");
    let binary = PathBuf::from("packages/standalone/current/codex");

    assert_eq!(
        classify_updater_skew(42, managed.clone(), managed.clone(), false, binary.clone()),
        None
    );
    assert_eq!(
        classify_updater_skew(42, updater.clone(), managed.clone(), false, binary.clone()),
        Some(UpdaterSkew {
            updater_pid: 42,
            updater_exe: updater,
            managed_exe: managed.clone(),
            updater_exe_deleted: false,
            managed_bin_relative: binary.clone(),
        })
    );
    assert_eq!(
        classify_updater_skew(42, managed.clone(), managed.clone(), true, binary.clone()),
        Some(UpdaterSkew {
            updater_pid: 42,
            updater_exe: managed.clone(),
            managed_exe: managed,
            updater_exe_deleted: true,
            managed_bin_relative: binary,
        })
    );
}

#[test]
fn updater_skew_requires_control_socket_and_valid_pid_record() {
    let home = tempfile::tempdir().expect("tempdir");
    assert_eq!(updater_skew_under(home.path()), None);

    let control = home.path().join("app-server-control");
    std::fs::create_dir_all(&control).expect("control directory");
    std::fs::write(control.join("app-server-control.sock"), b"").expect("socket marker");
    assert_eq!(updater_skew_under(home.path()), None);

    let daemon = home.path().join("app-server-daemon");
    std::fs::create_dir_all(&daemon).expect("daemon directory");
    std::fs::write(daemon.join("app-server-updater.pid"), b"not json").expect("invalid pid record");
    assert_eq!(updater_skew_under(home.path()), None);
}

#[test]
fn toggle_uses_symmetric_start_and_stop_commands() {
    assert_eq!(control_args(true), ["remote-control", "start"]);
    assert_eq!(control_args(false), ["remote-control", "stop"]);
    assert_eq!(action(true), "start");
    assert_eq!(action(false), "stop");
}

#[test]
fn failed_commands_retry_recovery_first_and_settle_only_for_start() {
    assert_eq!(
        failed_command_retry(true, true),
        FailedCommandRetry::AfterStaleRecovery
    );
    assert_eq!(
        failed_command_retry(false, true),
        FailedCommandRetry::AfterStaleRecovery
    );
    assert_eq!(
        failed_command_retry(true, false),
        FailedCommandRetry::AfterStartSettle
    );
    assert_eq!(failed_command_retry(false, false), FailedCommandRetry::None);
}

#[test]
fn commands_anchor_descendants_to_codex_home() {
    let bin = Path::new("/home/u/.codex/packages/standalone/current/codex");
    let home = Path::new("/home/u/.codex");
    let login_env = BTreeMap::from([
        ("CODEX_HOME".to_owned(), home.to_string_lossy().into_owned()),
        ("CODEX_SQLITE_HOME".to_owned(), "/home/u/base".to_owned()),
        ("HOME".to_owned(), "/home/u".to_owned()),
    ]);
    for args in [control_args(true), control_args(false)] {
        let command = control_command(bin, &args, home, &login_env);
        assert_eq!(command.get_current_dir(), Some(home));
        assert_eq!(
            command.get_envs().collect::<Vec<_>>(),
            vec![
                (OsStr::new("CODEX_HOME"), Some(home.as_os_str())),
                (
                    OsStr::new("CODEX_SQLITE_HOME"),
                    Some(OsStr::new("/home/u/base"))
                ),
                (OsStr::new("HOME"), Some(OsStr::new("/home/u"))),
            ]
        );
        assert_eq!(command.get_program(), bin.as_os_str());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            args.iter().map(OsStr::new).collect::<Vec<_>>()
        );
    }
    let cleared = control_command(
        bin,
        &control_args(true),
        home,
        &BTreeMap::from([("HOME".to_owned(), "/home/u".to_owned())]),
    );
    assert_eq!(
        cleared.get_envs().collect::<Vec<_>>(),
        vec![
            (OsStr::new("CODEX_HOME"), None),
            (OsStr::new("CODEX_SQLITE_HOME"), None),
            (OsStr::new("HOME"), Some(OsStr::new("/home/u"))),
        ]
    );
}

#[cfg(unix)]
#[test]
fn run_command_reports_exit_status_and_stderr() {
    let home = tempfile::tempdir().expect("tempdir");
    let Err(ControlError::Exit {
        action,
        status,
        stderr,
        ..
    }) = run_command(
        Path::new("sh"),
        &["-c", "echo boom >&2; exit 3"],
        true,
        home.path(),
        &BTreeMap::new(),
    )
    else {
        panic!("nonzero command should report its exit");
    };
    assert_eq!(action, "start");
    assert_eq!(status.code(), Some(3));
    assert_eq!(stderr, "boom");

    assert!(run_command(Path::new("true"), &[], false, home.path(), &BTreeMap::new()).is_ok());
}

#[cfg(unix)]
fn pid_record(pid: u32) -> PidRecord {
    PidRecord {
        pid,
        process_start_time: "Mon Jul 13 02:03:45 2026".to_owned(),
        #[cfg(target_os = "linux")]
        process_identity: None,
    }
}

#[cfg(unix)]
fn stale_snapshot(home: &Path) -> ProcessSnapshot {
    let uid = crate::proc::own_uid().expect("unix uid");
    let updater = home.join("packages/standalone/releases/0.144.3/bin/codex");
    ProcessSnapshot {
        app_state: 'Z',
        app_parent: 41,
        app_uid: uid,
        app_identity_matches: true,
        updater_state: 'S',
        updater_uid: uid,
        updater_identity_matches: true,
        updater_exe: updater.clone(),
        updater_argv: [
            updater.into_os_string(),
            OsString::from("app-server"),
            OsString::from("daemon"),
            OsString::from("pid-update-loop"),
        ]
        .into(),
        updater_children: vec![42],
    }
}

#[cfg(unix)]
#[test]
fn recovery_requires_exact_owned_zombie_tree() {
    let home = Path::new("/home/u/.codex");
    let (app, updater) = (pid_record(42), pid_record(41));
    assert_eq!(
        stale_updater_pid(home, &app, &updater, &stale_snapshot(home)),
        Some(41)
    );
    type SnapshotMutator = fn(&mut ProcessSnapshot);
    let mutators: [(&str, SnapshotMutator); 8] = [
        ("live app", |s| s.app_state = 'S'),
        ("reused app pid", |s| s.app_identity_matches = false),
        ("wrong owner", |s| {
            s.updater_uid = s.updater_uid.saturating_add(1)
        }),
        ("reused updater pid", |s| s.updater_identity_matches = false),
        ("unrelated parent", |s| s.app_parent = 7),
        ("extra child", |s| s.updater_children.push(43)),
        ("unrelated exe", |s| {
            s.updater_exe = PathBuf::from("/tmp/codex")
        }),
        ("unrelated argv", |s| {
            s.updater_argv[3] = OsString::from("something-else")
        }),
    ];
    for (label, mutate) in mutators {
        let mut snapshot = stale_snapshot(home);
        mutate(&mut snapshot);
        assert_eq!(
            stale_updater_pid(home, &app, &updater, &snapshot),
            None,
            "{label}"
        );
    }
}

#[test]
fn pid_record_requires_upstream_identity_fields() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("app-server.pid");
    assert!(read_pid_record(&path).expect("missing").is_none());

    std::fs::write(
        &path,
        r#"{"pid":42,"processStartTime":"Mon Jul 13 02:08:48 2026"}"#,
    )
    .expect("write valid record");
    let record = read_pid_record(&path)
        .expect("readable")
        .expect("valid record");
    assert_eq!(record.pid, 42);

    std::fs::write(&path, r#"{"pid":42}"#).expect("write incomplete record");
    assert!(read_pid_record(&path).is_err());

    std::fs::write(
        &path,
        r#"{"pid":0,"processStartTime":"Mon Jul 13 02:08:48 2026"}"#,
    )
    .expect("write zero pid record");
    assert!(read_pid_record(&path).is_err());
}

fn write_app_record(home: &Path, body: &str) {
    let state_dir = home.join("app-server-daemon");
    std::fs::create_dir_all(&state_dir).expect("mkdir");
    std::fs::write(state_dir.join("app-server.pid"), body).expect("write record");
}

fn start_time(pid: u32) -> String {
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "lstart="])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn native_record(pid: u32) -> String {
    let mut record = serde_json::json!({"pid": pid, "processStartTime": start_time(pid)});
    if cfg!(target_os = "linux") {
        record["processIdentity"] = serde_json::json!({
            "bootId": crate::proc::boot_id().expect("boot id"),
            "startTicks": crate::proc::stat_metrics(pid).expect("stat").start_ticks,
        });
    }
    record.to_string()
}

#[cfg(unix)]
#[test]
fn an_app_server_runs_under_a_home_only_while_its_recorded_process_lives() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path();
    assert!(!app_server_runs_under(home), "no record");

    let mut process = Command::new("sleep").arg("60").spawn().expect("spawn");
    let pid = process.id();
    let record = |start: &str| format!(r#"{{"pid":{pid},"processStartTime":"{start}"}}"#);

    write_app_record(home, "{not json");
    assert!(!app_server_runs_under(home), "malformed record");
    write_app_record(home, &record("Thu Jan  1 00:00:00 1970"));
    assert!(!app_server_runs_under(home), "another process's start time");

    let started = start_time(pid);
    write_app_record(home, &record(&started));
    assert!(app_server_runs_under(home), "live process, true start time");
    let other = tempfile::tempdir().expect("tempdir");
    let state_dir = other.path().join("app-server-daemon");
    std::fs::create_dir_all(&state_dir).expect("mkdir");
    std::fs::write(state_dir.join("app-server-updater.pid"), record(&started)).expect("write");
    assert!(!app_server_runs_under(other.path()), "updater record only");

    process.kill().expect("kill");
    let deadline = Instant::now() + Duration::from_secs(5);
    while app_server_runs_under(home) {
        assert!(Instant::now() < deadline, "zombie");
        std::thread::sleep(Duration::from_millis(20));
    }
    process.wait().expect("wait");
    assert!(!app_server_runs_under(home), "dead pid");
}

struct StandInDaemon {
    reply: std::sync::Arc<std::sync::Mutex<serde_json::Value>>,
    connections: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl StandInDaemon {
    fn serve(home: &Path, reply: serde_json::Value) -> Self {
        use std::sync::atomic::Ordering;
        use tungstenite::Message;

        let socket = control_socket(home);
        std::fs::create_dir_all(socket.parent().expect("parent")).expect("mkdir");
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
        let daemon = Self {
            reply: std::sync::Arc::new(std::sync::Mutex::new(reply)),
            connections: std::sync::Arc::default(),
        };
        let (reply, connections) = (daemon.reply.clone(), daemon.connections.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                connections.fetch_add(1, Ordering::SeqCst);
                let Ok(mut peer) = tungstenite::accept(stream.expect("accept")) else {
                    continue;
                };
                while let Ok(Message::Text(frame)) = peer.read() {
                    let request: serde_json::Value =
                        serde_json::from_str(&frame).expect("a JSON-RPC frame");
                    let result = match request["method"].as_str() {
                        Some("initialize") => serde_json::json!({"userAgent": "codex/0.154.0"}),
                        Some("thread/loaded/list") => reply.lock().expect("reply").clone(),
                        _ => continue,
                    };
                    let response = serde_json::json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
                    if peer
                        .send(Message::Text(response.to_string().into()))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        });
        daemon
    }

    fn answer(&self, reply: serde_json::Value) {
        *self.reply.lock().expect("reply") = reply;
    }

    fn connections(&self) -> usize {
        self.connections.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(unix)]
#[test]
fn a_live_daemon_answers_with_the_threads_its_own_socket_lists() {
    use serde_json::json;

    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path();
    let mut process = Command::new("sleep").arg("60").spawn().expect("spawn");
    let pid = process.id();
    let record = |start: &str| format!(r#"{{"pid":{pid},"processStartTime":"{start}"}}"#);
    let started = native_record(pid);
    write_app_record(home, &started);
    let live = |count| DaemonSessions::Live(std::num::NonZeroUsize::new(count).expect("nonzero"));
    let env = |extra: &[(&str, &str)]| -> BTreeMap<String, String> {
        extra
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .chain([
                ("CODEX_HOME".to_owned(), home.display().to_string()),
                (
                    "RIMZ_TEST_CODEX_LOADED_THREADS_MS".to_owned(),
                    "30000".to_owned(),
                ),
            ])
            .collect()
    };
    let timeout = super::super::loaded_threads_timeout(&env(&[]));
    let sessions_under = |home: &Path| sessions_under(home, timeout);

    assert_eq!(sessions_under(home), DaemonSessions::Unknown, "no socket");

    let daemon = StandInDaemon::serve(home, json!({"data": []}));
    assert_eq!(sessions_under(home), DaemonSessions::Clear, "empty set");
    assert_eq!(daemon.connections(), 1);
    daemon.answer(json!({"data": ["thread-a"], "nextCursor": "next"}));
    assert_eq!(
        sessions_under(home),
        DaemonSessions::Unknown,
        "endless pages"
    );
    daemon.answer(json!({"data": ["thread-a", "thread-b"]}));
    assert_eq!(sessions_under(home), live(2));
    daemon.answer(json!({}));
    assert_eq!(sessions_under(home), DaemonSessions::Unknown, "wire drift");

    let other = tempfile::tempdir().expect("tempdir");
    let elsewhere = StandInDaemon::serve(other.path(), json!({"data": ["thread-c"]}));
    let override_path = control_socket(other.path()).display().to_string();
    daemon.answer(json!({"data": []}));
    for sock in [override_path.as_str(), ""] {
        let env = env(&[("RIMZ_CODEX_APP_SERVER_SOCK", sock)]);
        assert_eq!(writes_history(&env), DaemonSessions::Clear, "{sock:?}");
    }
    daemon.answer(json!({"data": ["thread-a"]}));
    assert_eq!(
        writes_history(&env(&[("RIMZ_CODEX_APP_SERVER_SOCK", "")])),
        live(1)
    );
    assert_eq!(elsewhere.connections(), 0);

    let asked = daemon.connections();
    write_app_record(home, &record("Thu Jan  1 00:00:00 1970"));
    assert_eq!(sessions_under(home), DaemonSessions::Clear, "start time");
    std::fs::remove_file(home.join("app-server-daemon/app-server.pid")).expect("remove");
    assert_eq!(sessions_under(home), DaemonSessions::Clear, "no record");
    write_app_record(home, &started);
    process.kill().expect("kill");
    let deadline = Instant::now() + Duration::from_secs(5);
    while app_server_runs_under(home) {
        assert!(Instant::now() < deadline, "zombie");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(sessions_under(home), DaemonSessions::Clear, "zombie");
    process.wait().expect("wait");
    assert_eq!(sessions_under(home), DaemonSessions::Clear, "dead pid");
    assert_eq!(daemon.connections(), asked);
}

#[cfg(unix)]
#[test]
fn malformed_or_unreadable_pid_records_report_unknown_without_opening_socket() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path();
    let daemon = StandInDaemon::serve(home, serde_json::json!({"data": []}));
    let timeout = super::super::loaded_threads_timeout(&BTreeMap::new());
    let path = home.join("app-server-daemon/app-server.pid");

    assert_eq!(sessions_under(home, timeout), DaemonSessions::Clear);
    for (label, body) in [
        ("invalid json", "{not json"),
        ("zero pid", r#"{"pid":0,"processStartTime":"x"}"#),
        ("blank start time", r#"{"pid":1,"processStartTime":"   "}"#),
    ] {
        write_app_record(home, body);
        assert!(!app_server_runs_under(home), "{label}");
        assert_eq!(
            sessions_under(home, timeout),
            DaemonSessions::Unknown,
            "{label}"
        );
    }

    std::fs::remove_file(&path).expect("remove");
    std::fs::create_dir(&path).expect("mkdir at pid record");
    assert!(!app_server_runs_under(home), "unreadable");
    assert_eq!(
        sessions_under(home, timeout),
        DaemonSessions::Unknown,
        "unreadable"
    );

    std::fs::remove_dir(&path).expect("rmdir");
    write_app_record(home, r#"{"pid":4294967295,"processStartTime":"dead"}"#);
    assert!(!app_server_runs_under(home), "readable dead record");
    assert_eq!(
        sessions_under(home, timeout),
        DaemonSessions::Clear,
        "readable dead record"
    );
    std::fs::remove_file(&path).expect("remove");
    assert_eq!(sessions_under(home, timeout), DaemonSessions::Clear);
    assert_eq!(daemon.connections(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn dead_pid_record_returns_false_without_spawning_ps() {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").expect("boot id");
    let before = crate::proc::testkit::spawn_count();
    for record in [
        serde_json::json!({"pid": u32::MAX, "processStartTime": "Mon Jul 13 02:03:45 2026"}),
        serde_json::json!({
            "pid": u32::MAX,
            "processStartTime": "Mon Jul 13 02:03:45 2026",
            "processIdentity": {"bootId": boot.trim(), "startTicks": 1}
        }),
    ] {
        let record: PidRecord = serde_json::from_value(record).expect("record");
        assert!(!pid_record_matches(&record));
    }
    assert_eq!(crate::proc::testkit::spawn_count(), before);
}
