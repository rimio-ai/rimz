use super::*;
use std::sync::{Condvar, Mutex};

fn entry(root: &Path) -> Entry {
    serde_json::from_value(json!({
        "root":root, "server":"rust", "nonce":"test", "broker_pid":1,
        "broker_start_token":"test", "state":"ready", "started_at_ms":0,
        "estimate_bytes":0, "settings_hash":"", "request_count":0, "peak_rss_kb":0, "leases":[]
    }))
    .unwrap()
}

#[test]
fn failed_liveness_checks_command_sandbox() {
    let root = Path::new("/checkout");
    for denied in [true, false] {
        let error = select_with_probe(
            root,
            &[entry(root)],
            &BTreeMap::new(),
            Some("rust"),
            None,
            Some(Surface::Cli),
            || denied,
        )
        .unwrap_err();
        if denied {
            assert!(
                matches!(&error, QueryErr::Failed(LspErr::CommandSandbox)),
                "{error}"
            );
            assert_eq!(error.exit_code(), 1);
            continue;
        }
        assert!(
            matches!(
                &error,
                QueryErr::Server(ServerErr::Unavailable {
                    reason: UnavailableReason::Crashed,
                    ..
                })
            ),
            "{error}"
        );
        assert_eq!(error.exit_code(), 3);
    }
    let error = select_with_probe(
        root,
        &[],
        &BTreeMap::new(),
        None,
        None,
        Some(Surface::Cli),
        || panic!("an absent entry must not probe"),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        QueryErr::Server(ServerErr::Unavailable {
            reason: UnavailableReason::NoneConfigured,
            ..
        })
    ));
    let stopped = Entry {
        state: State::Stopped {
            reason: registry::StopReason::Released,
            at_ms: 0,
        },
        ..entry(root)
    };
    let error = select_with_probe(
        root,
        &[stopped],
        &BTreeMap::new(),
        None,
        None,
        Some(Surface::Cli),
        || panic!("a stopped entry must not probe"),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        QueryErr::Server(ServerErr::Unavailable {
            reason: UnavailableReason::Stopped(registry::StopReason::Released),
            ..
        })
    ));
}

fn query_reply(response: Value) -> QueryErr {
    query_reply_with_wait(Some(response), QUERY_WAIT_MS)
}

fn query_reply_with_wait(response: Option<Value>, wait_ms: u64) -> QueryErr {
    query_response("workspace/symbol", response, wait_ms).unwrap_err()
}

fn query_response(
    method: &str,
    mut response: Option<Value>,
    wait_ms: u64,
) -> std::result::Result<Value, QueryErr> {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixListener;
    let root = tempfile::tempdir().unwrap();
    let entry = entry(root.path());
    let directory = registry::directory(root.path(), "rust").unwrap();
    std::fs::create_dir_all(&directory).unwrap();
    let listener = UnixListener::bind(directory.join("sock")).unwrap();
    if let Some(response) = &mut response {
        response["nonce"] = json!("test");
    }
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["op"], "query");
        if let Some(response) = response {
            writeln!(stream, "{response}").unwrap();
        } else {
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            assert_eq!(
                stream.read(&mut [0]).unwrap(),
                0,
                "client must close after timing out"
            );
        }
    });
    let result = request_with_wait(&entry, method, json!({}), wait_ms);
    server.join().unwrap();
    std::fs::remove_dir_all(directory).unwrap();
    result
}

#[test]
fn unsupported_methods_and_other_protocol_errors_propagate() {
    let missing = json!({"error":{"code":-32601,"message":"Method not found"}});
    for (method, response) in [
        ("textDocument/implementation", missing.clone()),
        ("workspace/symbol", missing),
        (
            "textDocument/implementation",
            json!({"error":{"code":-32603,"message":"internal error"}}),
        ),
    ] {
        let error = query_response(method, Some(response), QUERY_WAIT_MS).unwrap_err();
        assert!(
            matches!(error, QueryErr::Failed(LspErr::Protocol(_))),
            "{error}"
        );
    }
}

#[test]
fn unanswered_replies_preserve_the_answer_bound() {
    let cases = [
        (json!({"after_ms":60_000}), 60),
        (json!({}), 0),
        (json!({"after_ms":"bad"}), 0),
    ];
    let actual = cases
        .iter()
        .map(|(reply, _)| {
            let error = query_reply(json!({"unanswered":reply}));
            let seconds = match &error {
                QueryErr::Server(ServerErr::Unanswered { seconds, .. }) => Some(*seconds),
                _ => None,
            };
            (error.exit_code(), seconds, error.to_string())
        })
        .collect::<Vec<_>>();
    let expected = cases.iter().map(|(_, seconds)| (
        4,
        Some(*seconds),
        format!("rust did not answer within {seconds}s; use grep for this question and retry on the next"),
    )).collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

#[test]
fn socket_timeouts_are_unanswered() {
    let error = query_reply_with_wait(None, 0);
    assert_eq!(error.exit_code(), 4, "{error}");
    assert!(
        matches!(
            error,
            QueryErr::Server(ServerErr::Unanswered { seconds: 5, .. })
        ),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        "rust did not answer within 5s; use grep for this question and retry on the next"
    );
}

#[test]
fn missing_socket_is_still_a_query_failure() {
    let root = tempfile::tempdir().unwrap();
    let error =
        request_with_wait(&entry(root.path()), "workspace/symbol", json!({}), 0).unwrap_err();
    assert_eq!(error.exit_code(), 1);
    assert!(matches!(error, QueryErr::Failed(LspErr::Io(_))), "{error}");
}

#[test]
fn memory_refusal_preserves_the_brokers_figures() {
    let error = query_reply(json!({"refused":{
        "root":"/checkout", "server":"rust", "estimate_bytes":90_000,
        "available_bytes":5000, "swap_free_bytes":50_000, "reserve_bytes":1000, "holders":[]
    }}));
    assert_eq!(error.exit_code(), 4);
    assert!(error.to_string().contains("not started: memory short, needs 90 KB, 54 KB free (5 KB available + 50 KB swap, 1 KB reserved); use grep for this question and retry on the next"), "{error}");
}

#[test]
fn unparseable_refusals_are_still_not_ready() {
    for refused in [Value::Null, json!({"estimate_bytes":"bad"})] {
        let error = query_reply(json!({"refused":refused}));
        assert_eq!(error.exit_code(), 4);
        assert!(
            error.to_string().contains(
                "not started: memory short; use grep for this question and retry on the next"
            ),
            "{error}"
        );
    }
}

#[test]
fn watchdog_pressure_is_not_ready_but_other_stops_are_unavailable() {
    let error = query_reply(json!({"error":{"code":-32003,"message":"memory pressure"}}));
    assert_eq!(error.exit_code(), 4);
    assert!(
        error
            .to_string()
            .contains("stopped: memory pressure; use grep for this question and retry on the next"),
        "{error}"
    );
    for reason in [
        "idle",
        "evicted",
        "recycled",
        "crashed",
        "stopped by hand",
        "checkout removed",
        "released",
        "never leased",
        "team done",
    ] {
        let error = query_reply(json!({"error":{"code":-32003,"message":reason}}));
        assert_eq!(error.exit_code(), 3, "{reason}: {error}");
    }
}

#[test]
fn pool_overlaps_work_with_a_four_request_bound_and_preserves_order() {
    let state = Mutex::new((0, 0, false));
    let ready = Condvar::new();
    let result = bounded_map(&(0..12).collect::<Vec<_>>(), |index| {
        let mut state = state.lock().unwrap();
        state.0 += 1;
        state.1 = state.1.max(state.0);
        if state.0 == QUERY_WORKERS {
            state.2 = true;
            ready.notify_all();
        }
        let (mut state, timeout) = ready
            .wait_timeout_while(state, Duration::from_secs(2), |state| !state.2)
            .unwrap();
        let overlapped = !timeout.timed_out();
        state.0 -= 1;
        if overlapped {
            Ok(index * 2)
        } else {
            Err("workers did not overlap")
        }
    });
    assert_eq!(result.unwrap(), (0..12).map(|n| n * 2).collect::<Vec<_>>());
    assert_eq!(state.lock().unwrap().1, 4);
}

#[test]
fn pool_returns_the_first_input_error_with_its_type_intact() {
    let finished = Mutex::new(false);
    let ready = Condvar::new();
    let result = bounded_map(&[0, 1, 2], |index| -> std::result::Result<(), QueryErr> {
        Err(if *index == 0 {
            let (_guard, timeout) = ready
                .wait_timeout_while(
                    finished.lock().unwrap(),
                    Duration::from_secs(2),
                    |finished| !*finished,
                )
                .unwrap();
            assert!(!timeout.timed_out(), "later error must finish first");
            ServerErr::Indexing {
                server: "rust".into(),
                seconds: 30,
            }
            .into()
        } else {
            *finished.lock().unwrap() = true;
            ready.notify_all();
            ServerErr::Unavailable {
                root: "/checkout".into(),
                reason: UnavailableReason::Crashed,
            }
            .into()
        })
    });
    assert!(matches!(
        result,
        Err(QueryErr::Server(ServerErr::Indexing { seconds: 30, .. }))
    ));
}

#[test]
fn pool_claims_no_new_items_after_an_error() {
    let started = Mutex::new(0);
    let all_started = Condvar::new();
    let result = bounded_map(&(0..12).collect::<Vec<_>>(), |index| {
        let mut started = started.lock().unwrap();
        *started += 1;
        all_started.notify_all();
        let (_started, timeout) = all_started
            .wait_timeout_while(started, Duration::from_secs(2), |started| {
                *started < QUERY_WORKERS
            })
            .unwrap();
        assert!(!timeout.timed_out(), "workers must overlap");
        Err::<(), _>(*index)
    });
    assert_eq!(result, Err(0));
    assert_eq!(*started.lock().unwrap(), QUERY_WORKERS);
}

#[test]
fn pool_workers_inherit_the_scoped_env_frame() {
    let mut env = BTreeMap::new();
    env.insert("RIMZ_LSP_POOL_FRAME_TEST".into(), "inherited".into());
    let values = crate::utils::env::with_frame(env, PathBuf::from("/tmp"), || {
        bounded_map(
            &[0, 1, 2, 3],
            |_| -> std::result::Result<Option<String>, ()> {
                Ok(crate::utils::env::var("RIMZ_LSP_POOL_FRAME_TEST").ok())
            },
        )
        .unwrap()
    });
    assert_eq!(values, vec![Some("inherited".into()); 4]);
}

#[test]
fn execute_uses_configured_rust_analyzer_kind_for_alias_pass() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::Arc;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let file = src.join("lib.rs");
    std::fs::write(
        &file,
        "pub struct Target;\nuse crate::Target as Alias;\nfn use_it(_: Alias) {}\n",
    )
    .unwrap();
    let file_uri = url::Url::from_file_path(&file).unwrap().to_string();
    let target_loc = json!({
        "uri": file_uri,
        "range": {"start": {"line": 0, "character": 11}, "end": {"line": 0, "character": 17}}
    });
    let import_loc = json!({
        "uri": file_uri,
        "range": {"start": {"line": 1, "character": 11}, "end": {"line": 1, "character": 17}}
    });

    let mut row = entry(&root);
    row.kind = Some(crate::config::LspServerKind::Generic);
    let reg_dir = registry::directory(&root, "rust").unwrap();
    std::fs::create_dir_all(&reg_dir).unwrap();
    let _cleanup = Cleanup(reg_dir.clone());
    let sock = reg_dir.join("sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let done_bg = done.clone();
    let server = std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            if done_bg.load(Ordering::SeqCst) {
                break;
            }
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let result = match request["method"].as_str().unwrap() {
                "textDocument/references" => json!([target_loc, import_loc]),
                "textDocument/definition" => json!([target_loc]),
                other => panic!("unexpected method {other}"),
            };
            let reply = json!({"result": result, "nonce": "test"});
            writeln!(stream, "{reply}").unwrap();
        }
    });

    let servers = BTreeMap::from([(
        "rust".to_owned(),
        serde_json::from_value(json!({
            "command": ["my-wrapper"],
            "kind": "rust-analyzer",
            "extensions": ["rs"],
            "root-markers": []
        }))
        .unwrap(),
    )]);
    let target = Target::Position {
        path: PathBuf::from("src/lib.rs"),
        position: Position {
            line: 0,
            character: 11,
        },
    };
    let output = execute(&row, &servers, Verb::Refs, &target).unwrap();
    done.store(true, Ordering::SeqCst);
    let _ = UnixStream::connect(&sock);
    server.join().unwrap();

    let Output::Answer { result, .. } = output else {
        panic!("expected Answer");
    };
    let lines: Vec<_> = result
        .as_array()
        .unwrap()
        .iter()
        .map(|loc| loc["range"]["start"]["line"].as_u64().unwrap())
        .collect();
    assert!(
        lines.contains(&2),
        "configured kind = rust-analyzer must run alias pass: got lines {lines:?}"
    );
    let generic_servers = BTreeMap::from([(
        "rust".to_owned(),
        serde_json::from_value(json!({
            "command": ["my-wrapper"],
            "kind": "generic",
            "extensions": ["rs"],
            "root-markers": []
        }))
        .unwrap(),
    )]);
    let mut ra_row = entry(&root);
    ra_row.kind = Some(crate::config::LspServerKind::RustAnalyzer);
    assert_eq!(
        entry_kind(&ra_row, &generic_servers),
        Some(crate::config::LspServerKind::Generic)
    );
    assert_eq!(
        entry_kind(&ra_row, &BTreeMap::new()),
        Some(crate::config::LspServerKind::RustAnalyzer)
    );
}

#[test]
fn extensionless_paths_are_rejected_without_explicit_server() {
    let root = Path::new("/checkout");
    let rust_cfg: crate::config::LspServerConfig = serde_json::from_value(json!({
        "command": ["rust-analyzer"],
        "extensions": ["rs"],
        "root-markers": []
    }))
    .unwrap();
    let ruff_cfg: crate::config::LspServerConfig = serde_json::from_value(json!({
        "command": ["ruff", "server"],
        "extensions": ["py"],
        "root-markers": []
    }))
    .unwrap();
    let mut rust_entry = entry(root);
    rust_entry.kind = Some(crate::config::LspServerKind::RustAnalyzer);
    rust_entry.state = State::Stopped {
        reason: registry::StopReason::MemoryPressure,
        at_ms: 0,
    };
    let entries = vec![rust_entry];
    let rust_servers = BTreeMap::from([("rust".to_owned(), rust_cfg)]);
    let ruff_servers = BTreeMap::from([("ruff".to_owned(), ruff_cfg)]);
    let selected_server = |result: std::result::Result<Entry, QueryErr>| match result {
        Err(QueryErr::Server(ServerErr::MemoryPressure { server, .. })) => server,
        other => panic!("expected selection to reach stopped entry, got {other:?}"),
    };

    for path in ["Makefile", "foo."] {
        let error = select(
            root,
            &entries,
            &rust_servers,
            None,
            Some(Path::new(path)),
            Some(Surface::Cli),
        )
        .unwrap_err();
        assert_eq!(
            (error.exit_code(), error.server_error().is_some()),
            (1, false),
            "{path}"
        );
        assert_eq!(
            error.to_string(),
            "no language server handles files without an extension (rust covers .rs); use grep for this target",
            "{path}"
        );
    }

    let no_nav = select(
        root,
        &entries,
        &ruff_servers,
        None,
        Some(Path::new("Makefile")),
        Some(Surface::Cli),
    )
    .unwrap_err();
    assert_eq!(
        no_nav.to_string(),
        "no language server handles files without an extension; use grep for this target"
    );

    assert_eq!(
        selected_server(select(
            root,
            &entries,
            &rust_servers,
            Some("rust"),
            Some(Path::new("Makefile")),
            Some(Surface::Cli),
        )),
        "rust"
    );
    assert_eq!(
        selected_server(select(
            root,
            &entries,
            &rust_servers,
            None,
            None,
            Some(Surface::Cli),
        )),
        "rust"
    );
}

#[test]
fn unconfigured_live_server_handles_both_file_and_symbol_queries() {
    let root = Path::new("/checkout");
    let empty = BTreeMap::new();
    let stopped_row = |server: &str, kind: crate::config::LspServerKind| {
        let mut row = entry(root);
        row.server = server.into();
        row.kind = Some(kind);
        row.state = State::Stopped {
            reason: registry::StopReason::MemoryPressure,
            at_ms: 0,
        };
        row
    };
    let selected_server = |result: std::result::Result<Entry, QueryErr>| match result {
        Err(QueryErr::Server(ServerErr::MemoryPressure { server, .. })) => server,
        other => panic!("expected selection to reach stopped entry, got {other:?}"),
    };

    let rust = stopped_row("rust", crate::config::LspServerKind::RustAnalyzer);
    for path in [Some(Path::new("src/lib.rs")), None] {
        assert_eq!(
            selected_server(select(
                root,
                std::slice::from_ref(&rust),
                &empty,
                None,
                path,
                Some(Surface::Cli),
            )),
            "rust",
            "path={path:?}"
        );
    }

    let ruff = stopped_row("ruff", crate::config::LspServerKind::Ruff);
    for path in [Some(Path::new("app.py")), None] {
        let error = select(
            root,
            std::slice::from_ref(&ruff),
            &empty,
            None,
            path,
            Some(Surface::Cli),
        )
        .unwrap_err();
        assert!(
            matches!(
                error,
                QueryErr::Server(ServerErr::Unavailable {
                    reason: UnavailableReason::NoneConfigured,
                    ..
                })
            ),
            "non-navigating unconfigured row must not be selected for {path:?}: {error}"
        );
    }

    let ts = stopped_row("ts", crate::config::LspServerKind::Generic);
    for path in [Some(Path::new("src/lib.rs")), None] {
        let error = select(
            root,
            &[rust.clone(), ts.clone()],
            &empty,
            None,
            path,
            Some(Surface::Cli),
        )
        .unwrap_err();
        assert!(
            matches!(error, QueryErr::MultipleServers { .. }),
            "two unconfigured navigating rows must be ambiguous for {path:?}: {error}"
        );
    }

    let mut dead = entry(root);
    dead.kind = Some(crate::config::LspServerKind::RustAnalyzer);
    let dead_err = select_with_probe(
        root,
        &[dead],
        &empty,
        None,
        Some(Path::new("src/lib.rs")),
        Some(Surface::Cli),
        || false,
    )
    .unwrap_err();
    assert!(
        matches!(
            dead_err,
            QueryErr::Server(ServerErr::Unavailable {
                reason: UnavailableReason::Crashed,
                ..
            })
        ),
        "dead unconfigured row must still fail liveness: {dead_err}"
    );
}

#[test]
fn broker_synthesized_error_fails_alias_pass_while_keeping_ordinary_query_text() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};

    let plain = query_response(
        "workspace/symbol",
        Some(json!({"error":{"code":-32603,"message":"language-server protocol: broker is shutting down"}})),
        QUERY_WAIT_MS,
    )
    .unwrap_err();
    let marked = query_response(
        "workspace/symbol",
        Some(json!({"error":{"code":-32603,"message":"language-server protocol: broker is shutting down","broker":true}})),
        QUERY_WAIT_MS,
    )
    .unwrap_err();
    assert_eq!(marked.exit_code(), plain.exit_code());
    assert_eq!(marked.to_string(), plain.to_string());

    let run_alias_error = |alias_error: Value| -> std::result::Result<Output, QueryErr> {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let file = src.join("lib.rs");
        std::fs::write(
            &file,
            "pub fn target() {}\nuse crate::target as alias;\npub fn caller() { alias(); }\n",
        )
        .unwrap();
        let file_uri = url::Url::from_file_path(&file).unwrap().to_string();

        let mut row = entry(&root);
        row.kind = Some(crate::config::LspServerKind::RustAnalyzer);
        let socket_dir = registry::directory(&root, "rust").unwrap();
        std::fs::create_dir_all(&socket_dir).unwrap();
        let sock = socket_dir.join("sock");
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let done_server = done.clone();
        let server_uri = file_uri.clone();
        let server = std::thread::spawn(move || {
            while !done_server.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if done_server.load(Ordering::SeqCst) {
                    break;
                }
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let method = request["method"].as_str().unwrap_or("");
                let line_no = request["params"]["position"]["line"].as_u64().unwrap_or(0);
                let reply = match method {
                    "textDocument/references" => json!({
                        "nonce": "test",
                        "result": [
                            {"uri": server_uri, "range": {"start": {"line": 1, "character": 11}, "end": {"line": 1, "character": 17}}}
                        ]
                    }),
                    "textDocument/definition" if line_no == 0 => json!({
                        "nonce": "test",
                        "result": [
                            {"uri": server_uri, "range": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 13}}}
                        ]
                    }),
                    "textDocument/definition" => json!({
                        "nonce": "test",
                        "error": alias_error
                    }),
                    _ => json!({"nonce": "test", "result": []}),
                };
                writeln!(stream, "{reply}").unwrap();
            }
        });

        let servers = BTreeMap::from([(
            "rust".to_owned(),
            serde_json::from_value(json!({
                "command": ["rust-analyzer"],
                "extensions": ["rs"],
                "root-markers": []
            }))
            .unwrap(),
        )]);
        let target = Target::Position {
            path: PathBuf::from("src/lib.rs"),
            position: Position {
                line: 0,
                character: 7,
            },
        };
        let result = execute(&row, &servers, Verb::Refs, &target);
        done.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&sock);
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&socket_dir);
        result
    };

    let broker_err = run_alias_error(json!({
        "code": -32603,
        "message": "language-server protocol: broker is shutting down",
        "broker": true
    }))
    .err()
    .expect("broker-synthesized error must fail alias pass instead of dropping alias uses");
    assert_eq!(broker_err.exit_code(), 1);
    assert_eq!(broker_err.to_string(), plain.to_string());

    assert!(
        run_alias_error(json!({
            "code": -32603,
            "message": "file not in module graph"
        }))
        .is_ok(),
        "language-server error at alias position must stay unconfirmed"
    );
}
