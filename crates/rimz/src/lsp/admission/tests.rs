use super::*;

#[test]
fn idle_timeout_validation_names_machine_key_and_units() {
    let policy = crate::config::LspConfig {
        idle_timeout: "tomorrow".into(),
        ..Default::default()
    };
    let error = idle_timeout(&policy).unwrap_err().to_string();
    assert!(error.contains("idle-timeout"), "{error}");
    assert!(error.contains("s/m/h"), "{error}");
}

#[test]
fn recycle_min_validation_names_machine_key_and_units() {
    for raw in ["lots", "2X"] {
        let policy = serde_json::from_value(serde_json::json!({"recycle-min": raw})).unwrap();
        let result = validate_policy(&policy);
        assert!(result.is_err(), "invalid recycle-min must reject policy");
        let error = result.unwrap_err().to_string();
        assert!(error.contains("lsp.recycle-min"), "{error}");
        assert_eq!(
            error.matches("B/KB/KiB/MB/MiB/GB/GiB").count(),
            1,
            "{error}"
        );
    }
}

#[test]
fn server_arms_refuse_unread_settings() {
    for (kind, options, expected) in [
        (
            "ty",
            serde_json::json!({"ty":{}}),
            Some(
                "language server python: init-options key ty is not read by ty; use one of: logLevel, logFile, untrustedWorkspace, diagnosticMode, experimental, showSyntaxErrors, configuration, configurationFile, disableLanguageServices, inlayHints, completions, pythonExtension",
            ),
        ),
        (
            "ty",
            serde_json::json!({"python":{}}),
            Some(
                "language server python: init-options key python is not read by ty; use one of: logLevel, logFile, untrustedWorkspace, diagnosticMode, experimental, showSyntaxErrors, configuration, configurationFile, disableLanguageServices, inlayHints, completions, pythonExtension",
            ),
        ),
        (
            "ty",
            serde_json::json!({"logLevel":"info","logFile":"ty.log","untrustedWorkspace":true,"diagnosticMode":"openFilesOnly","experimental":{},"showSyntaxErrors":true,"configuration":{},"configurationFile":"ty.toml","disableLanguageServices":false,"inlayHints":{},"completions":{},"pythonExtension":{}}),
            None,
        ),
        (
            "pyright",
            serde_json::json!({"analysis":{}}),
            Some(
                "language server python: init-options key analysis is not read by pyright; use one of: python, pyright",
            ),
        ),
        (
            "ruff",
            serde_json::json!({"lineLength":100}),
            Some(
                "language server python: init-options key lineLength is not read by ruff; use one of: settings, globalSettings",
            ),
        ),
        (
            "basedpyright",
            serde_json::json!({"analysis":{}}),
            Some(
                "language server python: init-options key analysis is not read by basedpyright; use one of: python, basedpyright, pyright",
            ),
        ),
        (
            "ruff",
            serde_json::json!({"settings":{"lineLength":100}}),
            None,
        ),
        (
            "basedpyright",
            serde_json::json!({"python":{},"basedpyright":{},"pyright":{}}),
            None,
        ),
        ("rust-analyzer", serde_json::json!({"anything":true}), None),
        ("generic", serde_json::json!({"anything":true}), None),
    ] {
        let config = serde_json::from_value(serde_json::json!({"kind":kind,"command":["stub"],"extensions":["py"],"root-markers":["pyproject.toml"],"init-options":options})).unwrap();
        let error = validate_options("python", &config)
            .err()
            .map(|e| e.to_string());
        match expected {
            Some(expected) => assert!(
                error.as_deref().is_some_and(|e| e.contains(expected)),
                "{error:?}"
            ),
            None => assert!(error.is_none(), "{error:?}"),
        }
    }
}

#[test]
fn editor_check_on_save_requires_rust_analyzer() {
    for kind in [
        "ty",
        "pyright",
        "basedpyright",
        "ruff",
        "generic",
        "rust-analyzer",
    ] {
        let config = serde_json::from_value(serde_json::json!({"kind":kind,"command":["stub"],"extensions":["rs"],"root-markers":["Cargo.toml"],"editor-check-on-save":true})).unwrap();
        let error = validate_options("rust", &config)
            .err()
            .map(|e| e.to_string());
        if kind == "rust-analyzer" {
            assert!(error.is_none());
        } else {
            assert!(
                error.as_deref().is_some_and(|e| e.contains("language server rust: editor-check-on-save needs rust-analyzer; set kind = \"rust-analyzer\" or remove it")),
                "{kind}: {error:?}"
            );
        }
    }
}

#[test]
fn eviction_protects_busy_young_unready_and_own_servers_then_uses_lru() {
    let pid = std::process::id();
    let base: registry::Entry = serde_json::from_value(serde_json::json!({
        "root": "/victim", "server": "rust", "nonce": "n", "broker_pid": pid,
        "broker_start_token": crate::proc::process_start_token(pid).unwrap(),
        "server_pid": null, "server_start_token": null, "state": "ready",
        "started_at_ms": 0, "ready_at_ms": 100_000, "estimate_bytes": 100,
        "settings_hash": "s", "request_count": 1, "last_request_at_ms": 480_000,
        "peak_rss_kb": 0, "leases": []
    }))
    .unwrap();
    let mut entries = vec![base; 8];
    for (index, entry) in entries.iter_mut().enumerate() {
        entry.server = index.to_string();
    }
    entries[1].last_request_at_ms = Some(480_001);
    entries[2].ready_at_ms = Some(300_001);
    entries[3].ready_at_ms = None;
    entries[4].state = registry::State::Indexing;
    entries[5].root = "/self".into();
    entries[6].last_request_at_ms = Some(300_000);
    entries[7].broker_start_token = "dead".into();
    let candidates = eviction_candidates(entries, Path::new("/self"), "5", 600_000);
    assert_eq!(
        candidates
            .iter()
            .map(|entry| entry.server.as_str())
            .collect::<Vec<_>>(),
        ["6", "0"]
    );
}

#[test]
fn warm_start_charges_other_starting_servers_their_remaining_growth() {
    let pid = std::process::id();
    let other: registry::Entry = serde_json::from_value(serde_json::json!({
        "root": "/other", "server": "rust", "nonce": "n", "broker_pid": pid,
        "broker_start_token": crate::proc::process_start_token(pid).unwrap(),
        "server_pid": null, "server_start_token": null, "state": "starting",
        "started_at_ms": 0, "ready_at_ms": null, "estimate_bytes": 1000,
        "settings_hash": "s", "request_count": 0, "last_request_at_ms": null,
        "peak_rss_kb": 0, "leases": []
    }))
    .unwrap();
    let verdict = |entries: &[registry::Entry], rss_bytes: u64| {
        let shortfall = Shortfall {
            root: "/new".into(),
            server: "rust".into(),
            estimate_bytes: 1000,
            headroom: Headroom {
                available_bytes: 1500,
                swap_free_bytes: 0,
                reserve_bytes: 0,
            },
            holders: vec![Holder {
                root: "/other".into(),
                server: "rust".into(),
                rss_bytes,
            }],
        };
        warm_verdict(&shortfall, entries).unwrap()
    };
    let fits = |entries: &[registry::Entry], rss_bytes: u64| verdict(entries, rss_bytes).is_none();
    assert!(fits(&[], 0), "no other server: start");
    let deferred = verdict(std::slice::from_ref(&other), 0).expect("a fresh start: defer");
    assert_eq!(deferred["cause"], "memory");
    assert_eq!(deferred["pending_bytes"], 1000);
    let mut indexing = other.clone();
    indexing.state = registry::State::Indexing;
    let deferred = verdict(&[indexing.clone()], 400).expect("indexing short of its estimate");
    assert_eq!(deferred["pending_bytes"], 600);
    assert!(fits(&[indexing], 1000), "indexing at its estimate");
    assert!(
        fits(std::slice::from_ref(&other), 1000),
        "starting at its estimate"
    );
    let mut ready = other.clone();
    ready.state = registry::State::Ready;
    assert!(fits(&[ready], 0), "ready servers are not counted");
    let mut dead = other.clone();
    dead.broker_start_token = "dead".into();
    assert!(fits(&[dead], 0), "a dead broker is not counted");
    let mut own = other;
    own.root = "/new".into();
    assert!(fits(&[own], 0), "its own key is not counted");
}

#[test]
fn missing_publication_refuses_optional_but_errors_required_with_fix() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("entry.json");
    let refused = await_startup(
        root.path(),
        "rust",
        LspPolicy::Optional,
        &path,
        Duration::ZERO,
    )
    .unwrap()
    .unwrap_err();
    assert!(
        refused.contains("language server rust did not start within 0s"),
        "{refused}"
    );
    let refused_ms = await_startup(
        root.path(),
        "rust",
        LspPolicy::Optional,
        &path,
        Duration::from_millis(25),
    )
    .unwrap()
    .unwrap_err();
    assert!(
        refused_ms.contains("language server rust did not start within 25ms"),
        "{refused_ms}"
    );
    let dead = serde_json::json!({
        "root": root.path(), "server": "rust", "nonce": "n", "broker_pid": std::process::id(),
        "broker_start_token": "reused-pid", "server_pid": null, "server_start_token": null,
        "state": "ready", "started_at_ms": 0, "ready_at_ms": 0, "estimate_bytes": 100,
        "settings_hash": "s", "request_count": 0, "last_request_at_ms": null,
        "peak_rss_kb": 0, "leases": []
    });
    std::fs::write(&path, serde_json::to_vec(&dead).unwrap()).unwrap();
    assert!(
        await_startup(
            root.path(),
            "rust",
            LspPolicy::Optional,
            &path,
            Duration::ZERO
        )
        .unwrap()
        .is_err(),
        "a dead publication is not a successful startup"
    );
    let dead: registry::Entry = serde_json::from_value(dead).unwrap();
    assert!(
        running_holders(&[dead]).is_empty(),
        "a lost row must not report a stale server as a memory holder"
    );
    let error = await_startup(
        root.path(),
        "rust",
        LspPolicy::Required,
        &path,
        Duration::ZERO,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("check the server command"));
    assert!(error.contains("[lsp.servers.rust]"));
    assert!(
        crate::diag::lsp::recent()
            .iter()
            .any(|record| record.root == root.path()
                && record.event == "refused"
                && record.details["reason"] == refused)
    );
}

#[test]
fn required_queue_admits_only_the_oldest_when_memory_frees_and_times_out_with_holders() {
    let limit = Duration::from_secs(20);
    for position in [1, 2] {
        assert_eq!(
            required_decision(false, position, Duration::ZERO, limit),
            RequiredDecision::Wait
        );
    }
    assert_eq!(
        required_decision(true, 1, Duration::from_secs(5), limit),
        RequiredDecision::Admit
    );
    assert_eq!(
        required_decision(true, 2, Duration::from_secs(5), limit),
        RequiredDecision::Wait
    );
    assert_eq!(
        required_decision(true, 1, limit, limit),
        RequiredDecision::Timeout
    );
    let shortfall = Shortfall {
        root: "/new".into(),
        server: "rust".into(),
        estimate_bytes: 8000,
        headroom: Headroom {
            available_bytes: 5000,
            swap_free_bytes: 0,
            reserve_bytes: 1000,
        },
        holders: vec![Holder {
            root: "/held".into(),
            server: "rust".into(),
            rss_bytes: 6000,
        }],
    };
    assert_eq!(
        LspErr::QueueTimeout(Box::new(QueueTimeout {
            wait_timeout: "20s".into(),
            shortfall: shortfall.clone(),
        }))
        .to_string(),
        "language server rust is required but memory stayed short for 20s: needs 8 KB, 4 KB free (5 KB available, 1 KB reserved), held by /held rust (6 KB); stop one with rimz lsp stop, or lower [lsp] reserve-percent"
    );
    let record = serde_json::to_value(&shortfall).unwrap();
    assert_eq!(record["available_bytes"], 5000);
    assert_eq!(record["reserve_bytes"], 1000);
    assert_eq!(record["swap_free_bytes"], 0);
    assert_eq!(record.as_object().unwrap().len(), 7);
}

#[test]
fn memory_admission_preserves_reserve_and_rejects_overflow() {
    for (available, swap, estimate, reserve, expected) in [
        (40, 0, 20, 20, true),
        (39, 0, 20, 20, false),
        (1, 0, 20, 0, false),
        (1, 0, 2, 0, false),
        (u64::MAX, 0, u64::MAX, 1, false),
        (10, 30, 20, 20, true),
        (10, 29, 20, 20, false),
        (u64::MAX, 1, 1, 0, true),
    ] {
        assert_eq!(
            Headroom {
                available_bytes: available,
                swap_free_bytes: swap,
                reserve_bytes: reserve
            }
            .fits(estimate),
            expected
        );
        assert_eq!(
            Shortfall {
                root: "/new".into(),
                server: "rust".into(),
                estimate_bytes: estimate,
                headroom: Headroom {
                    available_bytes: available,
                    swap_free_bytes: swap,
                    reserve_bytes: reserve,
                },
                holders: vec![Holder {
                    root: "/held".into(),
                    server: "rust".into(),
                    rss_bytes: 6000,
                }],
            }
            .fits(),
            expected
        );
    }
}

#[test]
fn headroom_fragment_uses_admission_free_and_omits_zero_swap() {
    for (available, swap, reserve, free, fragment) in [
        (
            5000,
            50_000,
            1000,
            54_000,
            "54 KB free (5 KB available + 50 KB swap, 1 KB reserved)",
        ),
        (
            5000,
            0,
            1000,
            4000,
            "4 KB free (5 KB available, 1 KB reserved)",
        ),
        (5000, 0, 6000, 0, "0 B free (5 KB available, 6 KB reserved)"),
    ] {
        let headroom = Headroom {
            available_bytes: available,
            swap_free_bytes: swap,
            reserve_bytes: reserve,
        };
        assert_eq!(headroom.to_string(), fragment);
        assert_eq!(headroom.free_bytes(), free);
    }
}

#[test]
fn refusal_without_swap_field_deserializes_with_zero_swap() {
    let shortfall: Shortfall = serde_json::from_value(serde_json::json!({
        "root": "/new", "server": "rust", "estimate_bytes": 8, "available_bytes": 3,
        "reserve_bytes": 1, "holders": []
    }))
    .unwrap();
    assert_eq!(shortfall.headroom.swap_free_bytes, 0);
}

#[test]
fn shortfall_json_preserves_key_order_and_ignores_unknown_keys() {
    let shortfall = Shortfall {
        root: "/new".into(),
        server: "rust".into(),
        estimate_bytes: 8000,
        headroom: Headroom {
            available_bytes: 5000,
            swap_free_bytes: 2000,
            reserve_bytes: 1000,
        },
        holders: vec![Holder {
            root: "/held".into(),
            server: "rust".into(),
            rss_bytes: 6000,
        }],
    };
    let expected = r#"{"root":"/new","server":"rust","estimate_bytes":8000,"available_bytes":5000,"swap_free_bytes":2000,"reserve_bytes":1000,"holders":[{"root":"/held","server":"rust","rss_bytes":6000}]}"#;
    assert_eq!(serde_json::to_string(&shortfall).unwrap(), expected);
    let with_extra = r#"{"root":"/new","server":"rust","estimate_bytes":8000,"available_bytes":5000,"swap_free_bytes":2000,"reserve_bytes":1000,"holders":[{"root":"/held","server":"rust","rss_bytes":6000}],"extra":true}"#;
    let decoded: Shortfall = serde_json::from_str(with_extra).unwrap();
    assert_eq!(serde_json::to_string(&decoded).unwrap(), expected);
}

#[test]
fn queue_timeout_free_figure_counts_swap_beyond_the_reserve() {
    let shortfall = Shortfall {
        root: "/new".into(),
        server: "rust".into(),
        estimate_bytes: 90_000,
        headroom: Headroom {
            available_bytes: 5000,
            swap_free_bytes: 50_000,
            reserve_bytes: 1000,
        },
        holders: vec![],
    };
    assert_eq!(shortfall.headroom.free_bytes(), 54_000);
    assert!(
        LspErr::QueueTimeout(Box::new(QueueTimeout {
            wait_timeout: "20s".into(),
            shortfall,
        }))
        .to_string()
        .contains("needs 90 KB, 54 KB free (5 KB available + 50 KB swap, 1 KB reserved)")
    );
}

#[test]
fn policy_reserve_uses_percentage_or_minimum_and_rejects_invalid_size() {
    let mut policy = crate::config::LspConfig {
        reserve_percent: 10,
        reserve_min: "8".into(),
        ..Default::default()
    };
    assert_eq!(reserve_bytes(&policy, 100).unwrap(), 10);
    policy.reserve_min = "20".into();
    assert_eq!(reserve_bytes(&policy, 100).unwrap(), 20);
    policy.reserve_min = "invalid".into();
    assert!(reserve_bytes(&policy, 100).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn queue_paths_keeps_fresh_foreign_ticket_and_expires_old_foreign_ticket() {
    let dir = tempfile::tempdir().unwrap();
    let current_ns = crate::proc::pid_namespace_id().unwrap();
    let foreign_token = format!("ns:{current_ns}9:42");
    let now_ms: u64 = 2_000_000_000_000;
    let fresh_ms = now_ms - (FOREIGN_QUEUE_MAX_AGE_MS - 1_000);
    let expired_ms = now_ms - FOREIGN_QUEUE_MAX_AGE_MS;

    let fresh_path = dir
        .path()
        .join(format!("{fresh_ms:020}-{}", uuid::Uuid::now_v7()));
    let expired_path = dir
        .path()
        .join(format!("{expired_ms:020}-{}", uuid::Uuid::now_v7()));
    let dead_path = dir
        .path()
        .join(format!("{now_ms:020}-{}", uuid::Uuid::now_v7()));

    for (path, token) in [
        (&fresh_path, foreign_token.as_str()),
        (&expired_path, foreign_token.as_str()),
        (&dead_path, "dead-token"),
    ] {
        std::fs::write(
            path,
            serde_json::to_vec(&QueueRecord {
                need_bytes: 1024,
                pid: 999_999,
                start_token: token.to_owned(),
            })
            .unwrap(),
        )
        .unwrap();
    }

    let kept =
        crate::proc::with_host_pid_ns_authority(false, || queue_paths_at_ms(dir.path(), now_ms))
            .unwrap();
    assert_eq!(kept, vec![fresh_path.clone()]);
    assert!(fresh_path.exists());
    assert!(!expired_path.exists());
    assert!(!dead_path.exists());

    let kept_on_host =
        crate::proc::with_host_pid_ns_authority(true, || queue_paths_at_ms(dir.path(), now_ms))
            .unwrap();
    assert!(kept_on_host.is_empty());
    assert!(!fresh_path.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn admit_launch_and_revive_refuse_foreign_pid_ns() {
    let current_ns = crate::proc::pid_namespace_id().expect("Linux PID namespace");
    let dir = tempfile::tempdir().unwrap();
    let seed_room = |name: &str, host_pid_ns: Option<String>| {
        let project = dir.path().join(name);
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        let resolved = crate::workspace::WorkspaceResolver::resolve(&project, None).unwrap();
        let paths =
            crate::disk::paths::StatePaths::for_workspace(resolved.workspace_id.clone()).unwrap();
        let mut rec = crate::workspace::record::WorkspaceRecord::from_resolved(&resolved);
        rec.rimz_bin = Some(PathBuf::from("/usr/bin/rimz"));
        rec.host_pid_ns = host_pid_ns;
        crate::workspace::record::write(&paths, &rec).unwrap();
        let runtime = crate::disk::paths::RuntimePaths::for_project_root(&project).unwrap();
        (project, runtime)
    };
    let server_map = |policy: &str| {
        let config: crate::config::LspServerConfig = serde_json::from_value(serde_json::json!({
            "command": ["true"],
            "extensions": ["rs"],
            "root-markers": ["Cargo.toml"],
            "policy": policy
        }))
        .unwrap();
        std::collections::BTreeMap::from([("rust".to_owned(), config)])
    };

    let (foreign_project, foreign_runtime) =
        seed_room("foreign-proj", Some(format!("{current_ns}9")));
    let no_held = std::collections::BTreeMap::new();
    let short_policy = crate::config::LspConfig {
        reserve_min: "1000000G".into(),
        ..Default::default()
    };
    let canonical_foreign = std::fs::canonicalize(&foreign_project).unwrap();
    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid).unwrap();
    let foreign_row = |broker_start_token: &str, leases: serde_json::Value| -> registry::Entry {
        serde_json::from_value(serde_json::json!({
            "root": canonical_foreign, "server": "rust", "nonce": "foreign-live", "broker_pid": pid,
            "broker_start_token": broker_start_token,
            "server_pid": null, "server_start_token": null, "state": "ready",
            "started_at_ms": 0, "ready_at_ms": 0, "estimate_bytes": 100,
            "settings_hash": "s", "request_count": 0, "last_request_at_ms": null,
            "peak_rss_kb": 0, "leases": leases
        }))
        .unwrap()
    };
    struct RegistryCleanup(PathBuf);
    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let lost = foreign_row(
        "gone",
        serde_json::json!([{"launch_id": null, "pid": pid, "start_token": token, "since_ms": 0}]),
    );
    for server_policy in ["optional", "required"] {
        let servers = server_map(server_policy);
        let request = AdmissionRequest {
            root: &foreign_project,
            project: &foreign_project,
            servers: &servers,
            held_servers: &no_held,
            policy: &short_policy,
            runtime: &foreign_runtime,
        };
        let mut queue = WaitQueue::default();
        let err = admit_launch(&request, &mut queue)
            .err()
            .expect("foreign namespace must refuse spawning an LSP broker");
        assert!(
            matches!(
                &err,
                LspErr::Protocol(msg)
                    if msg == "cannot start a language server broker from a private PID namespace; rerun outside the sandbox"
            ),
            "{server_policy}: expected private PID namespace refusal, got {err}"
        );
        assert!(queue.ticket.is_none(), "{server_policy}");
        assert!(queue_paths().unwrap().is_empty(), "{server_policy}");
        let _cleanup = RegistryCleanup(registry::directory(&lost.root, &lost.server).unwrap());
        registry::publish(&lost).unwrap();
        assert!(
            !revive(&request).expect("revive in foreign ns is a no-op"),
            "{server_policy}: foreign namespace must not revive a broker"
        );
        let row = registry::read_entries()
            .unwrap()
            .into_iter()
            .find(|entry| entry.root == lost.root);
        assert_eq!(row.as_ref(), Some(&lost), "{server_policy}");
    }

    let required_servers = server_map("required");
    for (name, host_pid_ns) in [
        ("pre-upgrade-proj", None),
        ("matching-proj", Some(current_ns.to_owned())),
    ] {
        let (project, runtime) = seed_room(name, host_pid_ns);
        let request = AdmissionRequest {
            root: &project,
            project: &project,
            servers: &required_servers,
            held_servers: &no_held,
            policy: &short_policy,
            runtime: &runtime,
        };
        let mut queue = WaitQueue::default();
        let admitted = admit_launch(&request, &mut queue).unwrap();
        assert_eq!(admitted.wait_for_required.len(), 1, "{name}");
        assert_eq!(queue_paths().unwrap().len(), 1, "{name}");
        drop(queue);
        assert!(queue_paths().unwrap().is_empty(), "{name}");
    }

    let existing = foreign_row(&token, serde_json::json!([]));
    let _cleanup = RegistryCleanup(registry::directory(&existing.root, &existing.server).unwrap());
    registry::publish(&existing).unwrap();
    let foreign_request = AdmissionRequest {
        root: &foreign_project,
        project: &foreign_project,
        servers: &required_servers,
        held_servers: &no_held,
        policy: &short_policy,
        runtime: &foreign_runtime,
    };
    let mut queue = WaitQueue::default();
    let admitted = admit_launch(&foreign_request, &mut queue).unwrap();
    assert_eq!(admitted.admitted.len(), 1);
    assert_eq!(admitted.admitted[0].nonce, "foreign-live");
    assert!(admitted.wait_for_required.is_empty());
    assert!(queue_paths().unwrap().is_empty());
}

#[test]
fn admit_launch_warns_with_state_reason_and_remedy_from_refusal() {
    use crate::trust::{HeldItemRefusal, ItemId, ItemKind, ItemState};

    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let runtime = crate::disk::paths::RuntimePaths::for_project_root(&project).unwrap();
    let servers = std::collections::BTreeMap::new();
    let policy = crate::config::LspConfig::default();
    let held_servers = std::collections::BTreeMap::from([
        (
            "alpha".to_owned(),
            HeldItemRefusal::direct(
                ItemId::new(ItemKind::Lsp, "alpha"),
                ItemState::New,
                None,
                Some(project.clone()),
            ),
        ),
        (
            "beta".to_owned(),
            HeldItemRefusal::direct(
                ItemId::new(ItemKind::Lsp, "beta"),
                ItemState::Changed,
                None,
                Some(project.clone()),
            ),
        ),
        (
            "broken".to_owned(),
            HeldItemRefusal::direct(
                ItemId::new(ItemKind::Lsp, "broken"),
                ItemState::Unreadable,
                Some("invalid [lsp.servers.broken]: expected a sequence".to_owned()),
                Some(project.clone()),
            ),
        ),
    ]);
    let request = AdmissionRequest {
        root: &project,
        project: &project,
        servers: &servers,
        held_servers: &held_servers,
        policy: &policy,
        runtime: &runtime,
    };
    let result = admit_launch(&request, &mut WaitQueue::default()).unwrap();
    assert_eq!(
        result.ignored_untrusted,
        vec![
            "project config declares language server alpha: project entry ignored (new); run `rimz trust grant lsp:alpha`",
            "project config declares language server beta: project entry ignored (changed); run `rimz trust grant lsp:beta`",
            "project config declares language server broken: project entry ignored (unreadable: invalid [lsp.servers.broken]: expected a sequence); fix readability, then run `rimz trust grant lsp:broken`",
        ]
    );
}

#[test]
fn killed_record_carries_pressure_samples_and_victim_rss() {
    let before = Headroom {
        available_bytes: 100,
        swap_free_bytes: 7,
        reserve_bytes: 150,
    };
    let after = crate::proc::memory::Memory {
        total_bytes: 1000,
        available_bytes: 200,
        swap_total_bytes: 1000,
        swap_free_bytes: 9,
    };
    let pressure = crate::proc::memory::Pressure {
        some_avg10: 1.5,
        full_avg10: 0.25,
    };
    let details = relief_details(
        registry::StopReason::MemoryPressure,
        500,
        400,
        before,
        after,
        Some(pressure),
    );
    assert_eq!(
        details,
        serde_json::json!({"reason": "memory pressure", "peak_rss_kb": 500, "free_before_bytes": 100, "free_after_bytes": 200, "swap_free_before_bytes": 7, "swap_free_after_bytes": 9, "victim_rss_kb": 400, "reserve_bytes": 150, "pressure_some_avg10": 1.5, "pressure_full_avg10": 0.25})
    );
    let details = relief_details(
        registry::StopReason::MemoryPressure,
        500,
        400,
        before,
        after,
        None,
    );
    assert!(details["pressure_some_avg10"].is_null());
    assert!(details["pressure_full_avg10"].is_null());
    assert_eq!(details.as_object().unwrap().len(), 10);
}

#[test]
fn queue_paths_skips_corrupt_ticket_without_blocking_live_tickets() {
    let dir = tempfile::tempdir().unwrap();
    let now_ms = crate::utils::time::unix_now_ms();
    let corrupt = dir
        .path()
        .join(format!("{:020}-{}", now_ms, uuid::Uuid::now_v7()));
    std::fs::write(&corrupt, b"{not valid json").unwrap();
    let valid = dir
        .path()
        .join(format!("{:020}-{}", now_ms + 1, uuid::Uuid::now_v7()));
    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid).unwrap();
    std::fs::write(
        &valid,
        serde_json::to_vec(&QueueRecord {
            need_bytes: 1024,
            pid,
            start_token: token,
        })
        .unwrap(),
    )
    .unwrap();

    let paths = queue_paths_at_ms(dir.path(), now_ms + 2)
        .expect("corrupt queue ticket must be skipped rather than failing queue discovery");
    assert_eq!(paths, vec![valid]);
    assert!(corrupt.exists());
}

#[test]
fn admit_query_ignores_victim_rss_when_server_pid_start_token_is_stale() {
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    let sandbox = tempfile::tempdir().unwrap();
    let bin_dir = sandbox.path().join("bin");
    let home = sandbox.path().join("home");
    let runtime = sandbox.path().join("runtime");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&runtime).unwrap();
    std::os::unix::fs::symlink(std::env::current_exe().unwrap(), bin_dir.join("rimz")).unwrap();

    let mut env = BTreeMap::new();
    env.insert("HOME".into(), home.display().to_string());
    env.insert("RIMZ_HOME".into(), home.join(".rimz").display().to_string());
    env.insert("XDG_RUNTIME_DIR".into(), runtime.display().to_string());
    let path = match std::env::var("PATH") {
        Ok(existing) if !existing.is_empty() => format!("{}:{existing}", bin_dir.display()),
        _ => bin_dir.display().to_string(),
    };
    env.insert("PATH".into(), path);

    crate::utils::env::with_frame(env, sandbox.path().to_path_buf(), || {
        assert!(crate::lsp::installed::may_stop());
        let pid = std::process::id();
        let token = crate::proc::process_start_token(pid).unwrap();
        assert_ne!(token, "0");
        assert!(
            crate::proc::tree_totals(pid).is_some_and(|totals| totals.rss_kb > 0),
            "test process must have nonzero tree RSS"
        );

        let victim_root = sandbox.path().join("victim");
        let caller_root = sandbox.path().join("caller");
        std::fs::create_dir_all(&victim_root).unwrap();
        std::fs::create_dir_all(&caller_root).unwrap();
        let victim_root = victim_root.canonicalize().unwrap();
        let caller_root = caller_root.canonicalize().unwrap();

        let victim_dir = registry::directory(&victim_root, "rust").unwrap();
        std::fs::create_dir_all(&victim_dir).unwrap();
        let listener = UnixListener::bind(victim_dir.join("sock")).unwrap();
        listener.set_nonblocking(true).unwrap();

        let victim_entry: registry::Entry = serde_json::from_value(serde_json::json!({
            "root": victim_root,
            "server": "rust",
            "nonce": "victim",
            "broker_pid": pid,
            "broker_start_token": token,
            "server_pid": pid,
            "server_start_token": "0",
            "state": "ready",
            "started_at_ms": 1,
            "ready_at_ms": 1,
            "estimate_bytes": 1,
            "settings_hash": "s",
            "request_count": 0,
            "last_request_at_ms": 1,
            "peak_rss_kb": 0,
            "leases": []
        }))
        .unwrap();
        registry::publish(&victim_entry).unwrap();

        let broker = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "timed out waiting for eviction");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => panic!("accept failed: {err}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            writeln!(stream, r#"{{"ok":true,"nonce":"victim"}}"#).unwrap();
        });

        let request = ServeRequest {
            root: caller_root.clone(),
            project: caller_root,
            server: "rust".into(),
            config: serde_json::from_value(serde_json::json!({
                "command": ["stub"],
                "extensions": ["rs"],
                "root-markers": ["Cargo.toml"]
            }))
            .unwrap(),
            policy: crate::config::LspConfig {
                reserve_percent: 100,
                reserve_min: "1000000000GB".into(),
                ..Default::default()
            },
            eager: false,
            settings_hash: "s".into(),
        };
        let _lock = registry::lock().unwrap();
        let shortfall = admit_query(&request, 1).unwrap();
        assert!(shortfall.is_some());
        broker.join().unwrap();

        let log_path = crate::disk::paths::rimz_home().join("logs/lsp.log.jsonl");
        let evicted: Vec<serde_json::Value> = std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|record| {
                record["event"] == "evicted" && record["root"] == serde_json::json!(victim_root)
            })
            .collect();
        assert_eq!(evicted.len(), 1, "expected one evicted event: {evicted:?}");
        assert_eq!(
            evicted[0]["details"]["victim_rss_kb"].as_u64(),
            Some(0),
            "stale server_start_token must report 0 victim_rss_kb: {:?}",
            evicted[0]
        );
        let mut live_entry = victim_entry;
        live_entry.server_start_token = Some(token);
        assert!(
            tree_rss_kb(&live_entry) > 0,
            "matching server_start_token must report nonzero tree RSS"
        );
    });
}

#[test]
fn revive_skips_invalid_policy_and_invalid_servers_without_spawning() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    let runtime = crate::disk::paths::RuntimePaths::for_project_root(&root).unwrap();
    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid).unwrap();
    assert_ne!(token, "0");

    let dir = registry::directory(&root, "rust").unwrap();
    struct RegistryCleanup(PathBuf);
    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RegistryCleanup(dir);

    let lost_entry: registry::Entry = serde_json::from_value(serde_json::json!({
        "root": root,
        "project": root,
        "server": "rust",
        "nonce": "dead-broker",
        "broker_pid": pid,
        "broker_start_token": "0",
        "server_pid": null,
        "server_start_token": null,
        "state": "ready",
        "started_at_ms": 1,
        "ready_at_ms": 1,
        "estimate_bytes": 1,
        "settings_hash": "s",
        "request_count": 0,
        "last_request_at_ms": null,
        "peak_rss_kb": 0,
        "leases": [{"launch_id": null, "pid": pid, "start_token": token, "since_ms": 1}]
    }))
    .unwrap();
    registry::publish(&lost_entry).unwrap();

    let held = BTreeMap::new();
    let cases = [
        (
            "invalid policy",
            crate::config::LspConfig {
                idle_timeout: "tomorrow".into(),
                ..Default::default()
            },
            serde_json::json!({
                "command": ["sh"],
                "extensions": ["rs"],
                "root-markers": ["Cargo.toml"]
            }),
        ),
        (
            "invalid memory-estimate",
            crate::config::LspConfig::default(),
            serde_json::json!({
                "command": ["sh"],
                "extensions": ["rs"],
                "root-markers": ["Cargo.toml"],
                "memory-estimate": "not-a-size"
            }),
        ),
        (
            "missing executable",
            crate::config::LspConfig::default(),
            serde_json::json!({
                "command": ["rimz-missing-lsp-binary-for-test"],
                "extensions": ["rs"],
                "root-markers": ["Cargo.toml"]
            }),
        ),
    ];

    for (label, policy, server_json) in cases {
        let mut servers = BTreeMap::new();
        servers.insert(
            "rust".into(),
            serde_json::from_value::<crate::config::LspServerConfig>(server_json).unwrap(),
        );
        let request = AdmissionRequest {
            root: &root,
            project: &root,
            servers: &servers,
            held_servers: &held,
            policy: &policy,
            runtime: &runtime,
        };
        let started = Instant::now();
        let revived = revive(&request).unwrap();
        assert!(
            !revived,
            "{label}: revive must return false without spawning"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{label}: revive must fail fast without waiting for startup"
        );
    }

    let log_path = crate::disk::paths::rimz_home().join("logs/lsp.log.jsonl");
    let refused = std::fs::read_to_string(&log_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| record["event"] == "refused" && record["root"] == serde_json::json!(root))
        .count();
    assert_eq!(refused, 0, "skipped revive must not log refused events");
}
