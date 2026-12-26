use super::*;

#[test]
fn socket_probe_only_classifies_eperm() {
    use rustix::io::Errno;
    for (errno, denied) in [
        (Errno::PERM, true),
        (Errno::NOENT, false),
        (Errno::CONNREFUSED, false),
        (Errno::ACCESS, false),
        (Errno::NOTDIR, false),
    ] {
        assert_eq!(
            socket_denied_with(|| Err(std::io::Error::from_raw_os_error(errno.raw_os_error()))),
            denied,
            "{errno}"
        );
    }
}

#[test]
fn lock_failure_checks_command_sandbox() {
    use crate::disk::lock::LockErr;
    use rustix::io::Errno;
    for denied in [true, false] {
        let error = lock_with_probe(
            || {
                Err(LockErr::Open {
                    path: "/runtime/admission.lock".into(),
                    source: std::io::Error::from_raw_os_error(Errno::ROFS.raw_os_error()),
                }
                .into())
            },
            || denied,
        )
        .err()
        .unwrap();
        if denied {
            assert!(matches!(&error, LspErr::CommandSandbox), "{error}");
            continue;
        }
        assert!(
            matches!(&error, LspErr::Lock(LockErr::Open { path, source })
                if path == Path::new("/runtime/admission.lock")
                    && source.raw_os_error() == Some(Errno::ROFS.raw_os_error())),
            "{error}"
        );
    }
}

#[test]
fn command_sandbox_error_names_recovery() {
    let text = LspErr::CommandSandbox.to_string();
    for required in [
        "Operation not permitted",
        "agent's command sandbox",
        "blocks the socket connection to RimZ's language-server broker",
        "Rerun it bare",
        "redirect",
        "pipe",
        "`;`",
        "`&&`",
        "`$?`",
        "`VAR=`",
        "a command with a routine-command rule runs outside the sandbox",
        "`rimz lsp stop` and `rimz lsp attach` have no such rule",
        "`[agents] allow-routine-rimz = false`: approve running those outside the sandbox",
    ] {
        assert!(text.contains(required), "missing {required}: {text}");
    }
    for wrong in ["use grep", "`rimz lsp` ran", "commands outside `rimz lsp`"] {
        assert!(!text.contains(wrong), "has {wrong}: {text}");
    }
}

#[test]
fn only_checkout_removal_and_lease_expiry_are_terminal() {
    for reason in [
        StopReason::Released,
        StopReason::NeverLeased,
        StopReason::CheckoutRemoved,
    ] {
        assert!(reason.is_terminal(), "{reason} ends the broker");
    }
    for reason in [
        StopReason::MemoryPressure,
        StopReason::Crashed,
        StopReason::StoppedByHand,
        StopReason::Recycled,
        StopReason::Untrusted,
    ] {
        assert!(!reason.is_terminal(), "{reason} permits restart");
    }
}

#[test]
fn stop_reasons_preserve_wire_strings() {
    for text in ["idle", "evicted", "team done", "recycled", "untrusted"] {
        let reason = serde_json::from_value::<StopReason>(serde_json::json!(text));
        assert!(reason.is_ok(), "{text} must be a stop reason");
        assert_eq!(reason.as_ref().unwrap().to_string(), text);
        assert_eq!(serde_json::to_value(reason.unwrap()).unwrap(), text);
    }
    for (reason, text) in [
        (StopReason::Released, "released"),
        (StopReason::CheckoutRemoved, "checkout removed"),
        (StopReason::MemoryPressure, "memory pressure"),
        (StopReason::Crashed, "crashed"),
        (StopReason::StoppedByHand, "stopped by hand"),
        (StopReason::NeverLeased, "never leased"),
    ] {
        assert_eq!(serde_json::to_value(reason).unwrap(), text);
        assert_eq!(
            serde_json::from_value::<StopReason>(serde_json::json!(text)).unwrap(),
            reason
        );
        assert_eq!(reason.to_string(), text);
    }
}

#[test]
fn registry_keys_are_stable_and_reject_path_components() {
    let key = key(Path::new("/checkout"), "rust").unwrap();
    assert_eq!(key.len(), 21);
    assert!(key.ends_with("-rust"));
    assert_eq!(key, super::key(Path::new("/checkout"), "rust").unwrap());
    assert!(super::key(Path::new("/checkout"), "../rust").is_err());
    assert!(
        directory_at(
            Path::new(&format!("/{}", "x".repeat(90))),
            Path::new("/checkout"),
            "rust"
        )
        .is_err()
    );
    assert!(
        directory_at(
            Path::new(&format!("/{}", "x".repeat(70))),
            Path::new("/checkout"),
            "rust"
        )
        .is_ok()
    );
}

fn sample_entry() -> Entry {
    Entry {
        kind: Some(crate::config::LspServerKind::RustAnalyzer),
        editor_check_on_save: Some(false),
        root: "/checkout".into(),
        project: Some("/project".into()),
        server: "rust".into(),
        nonce: "nonce".into(),
        broker_pid: 1,
        broker_start_token: "start".into(),
        broker_build_id: None,
        server_pid: Some(2),
        server_start_token: Some("server-start".into()),
        state: State::Ready,
        started_at_ms: 100,
        ready_at_ms: Some(200),
        estimate_bytes: 8000,
        settings_hash: "hash".into(),
        request_count: 0,
        last_request_at_ms: None,
        peak_rss_kb: 6,
        restarts: 0,
        last_crash: None,
        attached: Vec::new(),
        leases: vec![Lease {
            launch_id: Some("launch-1".to_owned().into()),
            pid: 3,
            start_token: "lease-start".into(),
            since_ms: 200,
        }],
    }
}

#[test]
fn unreadable_rows_are_skipped_recorded_once_and_never_swept() {
    let base = tempfile::tempdir().unwrap();
    let good = sample_entry();
    publish_at(
        &directory_at(base.path(), &good.root, &good.server).unwrap(),
        &good,
    )
    .unwrap();
    let garbage = base.path().join("garbage");
    std::fs::create_dir(&garbage).unwrap();
    std::fs::write(garbage.join("entry.json"), b"not json").unwrap();
    let mismatched = base.path().join("mismatched");
    std::fs::create_dir(&mismatched).unwrap();
    std::fs::write(
        mismatched.join("entry.json"),
        serde_json::to_vec(&good).unwrap(),
    )
    .unwrap();
    let newer = Entry {
        server: "newer".into(),
        ..sample_entry()
    };
    let newer_row = directory_at(base.path(), &newer.root, &newer.server).unwrap();
    std::fs::create_dir(&newer_row).unwrap();
    let state = serde_json::to_string(&State::Stopped {
        reason: StopReason::Released,
        at_ms: 1,
    })
    .unwrap()
    .replace("\"released\"", "\"from a newer build\"");
    let mut value = serde_json::to_value(&newer).unwrap();
    value["state"] = serde_json::from_str(&state).unwrap();
    std::fs::write(newer_row.join("entry.json"), value.to_string()).unwrap();
    let bad_rows = [garbage, mismatched, newer_row];

    let unreadable = || {
        crate::diag::lsp::recent()
            .into_iter()
            .filter(|record| {
                record.event == "unreadable_entry" && record.root.starts_with(base.path())
            })
            .map(|record| record.root)
            .collect::<Vec<_>>()
    };
    assert_eq!(read_entries_at(base.path()).unwrap(), [good]);
    let mut recorded = unreadable();
    recorded.sort();
    let mut expected = bad_rows.to_vec();
    expected.sort();
    assert_eq!(recorded, expected);
    read_entries_at(base.path()).unwrap();
    assert_eq!(unreadable().len(), bad_rows.len());

    sweep_at(base.path()).unwrap();
    for row in &bad_rows {
        assert!(
            row.join("entry.json").exists(),
            "{} was swept",
            row.display()
        );
    }
}

#[test]
fn registry_base_errors_stay_fatal() {
    let base = tempfile::tempdir().unwrap();
    assert!(
        read_entries_at(&base.path().join("absent"))
            .unwrap()
            .is_empty()
    );
    let file = base.path().join("file");
    std::fs::write(&file, b"").unwrap();
    assert!(read_entries_at(&file).is_err());
}

#[test]
fn registry_round_trip_and_kill_order() {
    let entry = sample_entry();
    assert_eq!(
        serde_json::from_value::<Entry>(serde_json::to_value(&entry).unwrap()).unwrap(),
        entry
    );
    let mut legacy = serde_json::to_value(&entry).unwrap();
    assert!(legacy.as_object().unwrap().contains_key("last_crash"));
    legacy.as_object_mut().unwrap().remove("last_crash");
    legacy.as_object_mut().unwrap().remove("attached");
    legacy.as_object_mut().unwrap().remove("kind");
    legacy
        .as_object_mut()
        .unwrap()
        .remove("editor_check_on_save");
    let parsed = serde_json::from_value::<Entry>(legacy);
    assert!(
        parsed.is_ok(),
        "legacy entries must remain readable: {parsed:?}"
    );
    let parsed = parsed.unwrap();
    assert!(parsed.attached.is_empty());
    assert!(parsed.kind.is_none());
    assert!(parsed.editor_check_on_save.is_none());
    let mut entries = vec![entry.clone(); 4];
    entries[0].server = "used-new".into();
    entries[0].request_count = 2;
    entries[0].last_request_at_ms = Some(400);
    entries[1].server = "unused-new".into();
    entries[1].started_at_ms = 300;
    entries[2].server = "used-old".into();
    entries[2].request_count = 1;
    entries[2].last_request_at_ms = Some(250);
    entries[3].server = "unused-old".into();
    kill_order(&mut entries);
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.server.as_str())
            .collect::<Vec<_>>(),
        ["unused-old", "used-old", "unused-new", "used-new"]
    );
    entries[3].last_request_at_ms = entries[1].last_request_at_ms;
    entries[3].started_at_ms = 50;
    kill_order(&mut entries);
    assert_eq!(entries[1].server, "used-new");
}

#[test]
fn dormant_state_preserves_stop_context() {
    for reason in [serde_json::Value::Null, serde_json::json!("idle")] {
        let value = serde_json::json!({"dormant": {"since_ms": 42, "reason": reason}});
        let state = serde_json::from_value::<State>(value.clone());
        assert!(
            state.is_ok(),
            "dormant must be addressable without a server"
        );
        assert_eq!(serde_json::to_value(state.unwrap()).unwrap(), value);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn sweep_keeps_live_foreign_broker_and_sweeps_dead_foreign_broker() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    let base = tempfile::tempdir().unwrap();
    let current_ns = crate::proc::pid_namespace_id().unwrap();
    let foreign_token = format!("ns:{current_ns}9:42");

    let mut live_entry = sample_entry();
    live_entry.root = base.path().join("live-root");
    live_entry.broker_pid = 999_999;
    live_entry.broker_start_token = foreign_token.clone();
    live_entry.leases[0].pid = 999_998;
    live_entry.leases[0].start_token = foreign_token.clone();
    let live_row = directory_at(base.path(), &live_entry.root, &live_entry.server).unwrap();
    publish_at(&live_row, &live_entry).unwrap();
    let listener = UnixListener::bind(live_row.join("sock")).expect("bind fake broker sock");
    let server_thread = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let _ = writeln!(stream, r#"{{"ok":true,"nonce":"nonce"}}"#);
        }
    });

    let mut dead_entry = sample_entry();
    dead_entry.root = base.path().join("dead-root");
    dead_entry.broker_pid = 999_997;
    dead_entry.broker_start_token = foreign_token.clone();
    dead_entry.leases[0].pid = 999_996;
    dead_entry.leases[0].start_token = foreign_token.clone();
    let dead_row = directory_at(base.path(), &dead_entry.root, &dead_entry.server).unwrap();
    publish_at(&dead_row, &dead_entry).unwrap();
    std::fs::write(dead_row.join("sock"), b"").unwrap();

    let foreign_project = base.path().join("host-room-project");
    std::fs::create_dir_all(&foreign_project).unwrap();
    let resolved = crate::workspace::WorkspaceResolver::resolve(&foreign_project, None).unwrap();
    let ws_paths =
        crate::disk::paths::StatePaths::for_workspace(resolved.workspace_id.clone()).unwrap();
    let mut rec = crate::workspace::record::WorkspaceRecord::from_resolved(&resolved);
    rec.rimz_bin = Some(PathBuf::from("/usr/bin/rimz"));
    rec.host_pid_ns = Some(format!("{current_ns}9"));
    crate::workspace::record::write(&ws_paths, &rec).unwrap();
    let mut crashed_host_entry = sample_entry();
    crashed_host_entry.root = foreign_project.clone();
    crashed_host_entry.project = Some(foreign_project);
    crashed_host_entry.broker_pid = 999_995;
    crashed_host_entry.broker_start_token = foreign_token.clone();
    crashed_host_entry.leases[0].pid = 999_994;
    crashed_host_entry.leases[0].start_token = foreign_token;
    let crashed_row = directory_at(
        base.path(),
        &crashed_host_entry.root,
        &crashed_host_entry.server,
    )
    .unwrap();
    publish_at(&crashed_row, &crashed_host_entry).unwrap();

    crate::proc::with_host_pid_ns_authority(false, || {
        assert_eq!(
            live_entry.broker_liveness(),
            crate::proc::ProcessLiveness::ForeignNamespace
        );
        assert!(
            !dead_entry.broker_is_alive(),
            "foreign-namespace broker must not pass same-namespace broker_is_alive"
        );
        assert!(
            !dead_entry.has_live_lease_holder(),
            "host observer must not treat dead foreign lease holder as live"
        );
        assert!(
            crashed_host_entry.has_live_lease_holder(),
            "foreign observer must preserve host lease holder so the host can revive"
        );

        let live = sweep_at(base.path()).unwrap();
        let _ = server_thread.join();
        assert_eq!(live, [live_entry]);
        assert!(live_row.join("entry.json").exists());
        assert!(
            !dead_row.exists(),
            "dead foreign-namespace broker directory must be swept"
        );
        assert!(
            crashed_row.join("entry.json").exists(),
            "foreign observer must keep crashed host broker row when host lease exists"
        );
    });
}

#[test]
fn checkout_entries_falls_back_to_lexical_normalization_after_checkout_removal() {
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let removed = tempfile::tempdir().unwrap();
    let canonical = std::fs::canonicalize(removed.path()).unwrap();
    drop(removed);
    assert!(!canonical.exists());

    let mut entry = sample_entry();
    entry.root = canonical.clone();
    entry.server = "removed_worktree".into();
    let row = directory(&entry.root, &entry.server).unwrap();
    let _cleanup = Cleanup(row);
    publish(&entry).unwrap();

    let direct: Vec<_> = checkout_entries(&canonical).unwrap().collect();
    let unnormalized: Vec<_> = checkout_entries(&canonical.join("sub").join(".."))
        .unwrap()
        .collect();
    assert_eq!(direct, [entry.clone()]);
    assert_eq!(unnormalized, [entry]);
}

#[test]
fn sweep_at_keeps_live_local_broker_without_connecting_to_its_socket() {
    use std::io::ErrorKind;
    use std::os::unix::net::UnixListener;

    let base = tempfile::tempdir().unwrap();
    let pid = std::process::id();
    let mut entry = sample_entry();
    entry.root = base.path().join("live-local");
    entry.broker_pid = pid;
    entry.broker_start_token = crate::proc::process_start_token(pid).unwrap();
    let row = directory_at(base.path(), &entry.root, &entry.server).unwrap();
    publish_at(&row, &entry).unwrap();
    let listener = UnixListener::bind(row.join("sock")).unwrap();
    listener.set_nonblocking(true).unwrap();

    let live = sweep_at(base.path()).unwrap();
    assert_eq!(live, [entry]);
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock),
        "sweep_at must not connect to a live local broker socket"
    );
}

#[test]
fn acknowledge_all_skips_dead_brokers() {
    use std::os::unix::net::UnixListener;
    let base = tempfile::tempdir().unwrap();
    let mut dead = sample_entry();
    dead.server = "dead".into();
    dead.broker_pid = std::process::id();
    dead.broker_start_token = "old".into();
    let mut live = sample_entry();
    live.broker_pid = std::process::id();
    live.broker_start_token = crate::proc::process_start_token(live.broker_pid).unwrap();
    let row = directory_at(base.path(), &live.root, &live.server).unwrap();
    std::fs::create_dir_all(&row).unwrap();
    let listener = UnixListener::bind(row.join("sock")).unwrap();
    let nonce = live.nonce.clone();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        writeln!(stream, "{{\"ok\":true,\"nonce\":\"{nonce}\"}}").unwrap();
        line
    });
    let op = serde_json::json!({"op": "release", "launch_id": null, "pid": 1});
    acknowledge_all_at(base.path(), [dead, live], &op).unwrap();
    assert!(server.join().unwrap().contains("\"release\""));
}

#[test]
fn register_lease_sends_single_lease_request_without_hello_probe() {
    use std::os::unix::net::UnixListener;
    let base = tempfile::tempdir().unwrap();
    let checkout = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(checkout.path()).unwrap();
    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid).unwrap();

    let mut live = sample_entry();
    live.root = root.clone();
    live.broker_pid = pid;
    live.broker_start_token = token.clone();
    let live_row = directory_at(base.path(), &live.root, &live.server).unwrap();
    publish_at(&live_row, &live).unwrap();
    let listener = UnixListener::bind(live_row.join("sock")).unwrap();

    let mut stopped = sample_entry();
    stopped.root = root.clone();
    stopped.server = "stopped".into();
    stopped.broker_pid = pid;
    stopped.broker_start_token = token;
    stopped.state = State::Stopped {
        reason: StopReason::Released,
        at_ms: 1,
    };
    let stopped_row = directory_at(base.path(), &stopped.root, &stopped.server).unwrap();
    publish_at(&stopped_row, &stopped).unwrap();

    let nonce = live.nonce.clone();
    let server = std::thread::spawn(move || {
        let mut ops = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            let op = request["op"].as_str().unwrap().to_owned();
            writeln!(stream, "{{\"ok\":true,\"nonce\":\"{nonce}\"}}").unwrap();
            let done = op == "lease";
            ops.push(op);
            if done {
                break;
            }
        }
        ops
    });

    register_lease_at(base.path(), &root, Some("launch-1"), pid).unwrap();
    assert_eq!(server.join().unwrap(), ["lease"]);
}

#[test]
fn entry_without_broker_build_id_parses_and_round_trips() {
    let legacy: Entry = serde_json::from_value(serde_json::json!({
        "root": "/checkout",
        "server": "rust",
        "nonce": "nonce",
        "broker_pid": 1,
        "broker_start_token": "start",
        "server_pid": null,
        "server_start_token": null,
        "state": "ready",
        "started_at_ms": 1,
        "ready_at_ms": null,
        "estimate_bytes": 0,
        "settings_hash": "hash",
        "request_count": 0,
        "last_request_at_ms": null,
        "peak_rss_kb": 0,
        "leases": []
    }))
    .unwrap();
    assert_eq!(legacy.broker_build_id, None);
    let serialized = serde_json::to_value(&legacy).unwrap();
    assert!(serialized.get("broker_build_id").is_none(), "{serialized}");

    let mut stamped = legacy;
    stamped.broker_build_id = Some("0123456789ab".into());
    let round_trip: Entry =
        serde_json::from_str(&serde_json::to_string(&stamped).unwrap()).unwrap();
    assert_eq!(round_trip.broker_build_id.as_deref(), Some("0123456789ab"));
}

#[cfg(target_os = "linux")]
#[test]
fn acknowledge_all_and_register_lease_skip_killed_foreign_broker() {
    use std::os::unix::net::UnixListener;
    let base = tempfile::tempdir().unwrap();
    let checkout = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(checkout.path()).unwrap();
    let pid = std::process::id();
    let current_ns = crate::proc::pid_namespace_id().unwrap();
    let foreign_token = format!("ns:{current_ns}9:42");

    let mut killed = sample_entry();
    killed.root = root.clone();
    killed.server = "killed".into();
    killed.broker_pid = 999_999;
    killed.broker_start_token = foreign_token.clone();
    let killed_row = directory_at(base.path(), &killed.root, &killed.server).unwrap();
    publish_at(&killed_row, &killed).unwrap();
    let dead_listener = UnixListener::bind(killed_row.join("sock")).unwrap();
    drop(dead_listener);

    let mut live = sample_entry();
    live.root = root.clone();
    live.server = "live".into();
    live.broker_pid = 999_998;
    live.broker_start_token = foreign_token;
    let live_row = directory_at(base.path(), &live.root, &live.server).unwrap();
    publish_at(&live_row, &live).unwrap();
    let listener = UnixListener::bind(live_row.join("sock")).unwrap();
    let nonce = live.nonce.clone();
    let live_sock = live_row.join("sock");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        if line.is_empty() {
            return line;
        }
        writeln!(stream, "{{\"ok\":true,\"nonce\":\"{nonce}\"}}").unwrap();
        line
    });

    let result = crate::proc::with_host_pid_ns_authority(false, || {
        assert_eq!(
            killed.broker_liveness(),
            crate::proc::ProcessLiveness::ForeignNamespace
        );
        assert_eq!(
            live.broker_liveness(),
            crate::proc::ProcessLiveness::ForeignNamespace
        );
        register_lease_at(base.path(), &root, Some("launch-1"), pid)
    });
    if result.is_err() {
        let _ = UnixStream::connect(&live_sock);
    }
    let received = server.join().unwrap();
    result.expect("killed foreign-namespace broker must be skipped without error");
    assert!(received.contains("\"lease\""), "{received}");
}
