use super::*;
use crate::lsp::registry::State;

#[test]
fn query_folder_uses_only_a_canonical_folder_inside_the_resolved_checkout() {
    let root = Path::new("/checkout");
    let actual = [
        Ok(PathBuf::from("/checkout/src")),
        Ok(PathBuf::from("/checkout")),
        Ok(PathBuf::from("/other-checkout/src")),
        Err(std::io::Error::other("deleted cwd")),
    ]
    .map(|cwd| query_folder(root, cwd));
    assert_eq!(actual, ["src", "", "", ""].map(PathBuf::from));
}

#[test]
fn query_server_names_include_config_and_checkout_rows_only() {
    let config = serde_json::from_value(
        serde_json::json!({"command":["stub"],"extensions":["rs"],"root-markers":[]}),
    )
    .unwrap();
    let mut context = QueryContext {
        root: "/checkout".into(),
        folder: PathBuf::new(),
        dir: PathBuf::new(),
        entries: vec![
            entry("/checkout", "registered", State::Ready),
            entry("/elsewhere", "elsewhere", State::Ready),
        ],
        servers: std::collections::BTreeMap::from([("configured".into(), config)]),
        held_servers: BTreeMap::new(),
        usage: None,
        server: None,
        surface: query::Surface::Cli,
    };
    let error = context.validate_server(Some("nope")).unwrap_err();
    assert_eq!(
        error.to_string(),
        "no language server named nope; configured: configured, registered"
    );
    assert!(context.validate_server(None).is_ok());
    assert!(context.validate_server(Some("configured")).is_ok());
    assert!(context.validate_server(Some("registered")).is_ok());
    assert!(context.validate_server(Some("elsewhere")).is_err());
    context.servers.clear();
    context.entries.clear();
    assert_eq!(
        context
            .validate_server(Some("nope"))
            .unwrap_err()
            .to_string(),
        "no language server named nope; configured: none configured"
    );
    let refusal = crate::trust::HeldItemRefusal::direct(
        crate::trust::ItemId::new(crate::trust::ItemKind::Lsp, "held"),
        crate::trust::ItemState::New,
        None,
        None,
    );
    let machine_cfg: crate::config::LspServerConfig = serde_json::from_value(
        serde_json::json!({"command":["stub"],"extensions":["rs"],"root-markers":[]}),
    )
    .unwrap();
    context.servers.insert("held".into(), machine_cfg);
    context.held_servers.insert("held".into(), refusal);
    let held_err = context.validate_server(Some("held")).unwrap_err();
    assert!(
        matches!(held_err, ServerSelectErr::Held(ref r) if r.grant_command() == "rimz trust grant lsp:held"),
        "expected held refusal over machine namesake, got {held_err:?}"
    );
}

#[test]
fn exit_rank_uses_severity_not_argument_order() {
    let codes = [0, 5, 6, 7, 1, 4, 3];
    for (rank, code) in codes.iter().enumerate() {
        for other in &codes[..=rank] {
            assert_eq!(exit_rank(*code, *other), *code);
            assert_eq!(exit_rank(*other, *code), *code);
        }
    }
}

#[test]
fn query_failures_reuse_server_conditions_only() {
    let context = QueryContext {
        root: "/repo".into(),
        folder: PathBuf::new(),
        dir: PathBuf::new(),
        entries: vec![],
        servers: BTreeMap::new(),
        held_servers: BTreeMap::new(),
        usage: None,
        server: None,
        surface: query::Surface::Cli,
    };
    let rust = entry("/repo", "rust", State::Ready);
    let python = entry("/repo", "python", State::Ready);
    for code in [1, 3, 4, 8, 9, 10] {
        let mut asker = Asker::new(&context, "def", Some(query::Surface::Cli));
        let mut requests = 0;
        for _ in 0..3 {
            let result = asker.ask(&rust, true, || {
                requests += 1;
                Err(match code {
                    3 => query::ServerErr::Unavailable {
                        root: "/repo".into(),
                        reason: query::UnavailableReason::NotRunning,
                    }
                    .into(),
                    4 => query::ServerErr::Indexing {
                        server: "rust".into(),
                        seconds: 30,
                    }
                    .into(),
                    8 => query::ServerErr::MemoryShort {
                        root: "/repo".into(),
                        server: "rust".into(),
                        shortfall: None,
                    }
                    .into(),
                    9 => query::ServerErr::MemoryPressure {
                        root: "/repo".into(),
                        server: "rust".into(),
                    }
                    .into(),
                    10 => query::ServerErr::Unanswered {
                        server: "rust".into(),
                        seconds: 60,
                    }
                    .into(),
                    _ => crate::lsp::LspErr::Protocol("bad request".into()).into(),
                })
            });
            assert_eq!(
                result.err().unwrap().exit_code(),
                if code >= 8 { 4 } else { code }
            );
        }
        assert_eq!(requests, if code == 1 { 3 } else { 1 });
        assert!(
            asker
                .ask(&python, true, || Ok(query::Output::Answer {
                    result: serde_json::Value::Null,
                    document_uri: None
                }))
                .is_ok()
        );
    }
}

#[test]
fn server_error_and_exit_codes_three_and_four_are_one_class() {
    use crate::lsp::LspErr;
    let errors: Vec<QueryErr> = vec![
        query::ServerErr::Unavailable {
            root: "/repo".into(),
            reason: query::UnavailableReason::NotRunning,
        }
        .into(),
        query::ServerErr::Indexing {
            server: "rust".into(),
            seconds: 10,
        }
        .into(),
        query::ServerErr::Unanswered {
            server: "rust".into(),
            seconds: 60,
        }
        .into(),
        query::ServerErr::MemoryShort {
            root: "/repo".into(),
            server: "rust".into(),
            shortfall: None,
        }
        .into(),
        query::ServerErr::MemoryPressure {
            root: "/repo".into(),
            server: "rust".into(),
        }
        .into(),
        QueryErr::UncoveredExtension {
            extension: Some("md".into()),
            coverage: BTreeMap::new(),
        },
        QueryErr::NoNavigatingServer {
            root: "/repo".into(),
        },
        QueryErr::MultipleServers {
            root: "/repo".into(),
            servers: std::collections::BTreeSet::from(["a".into(), "b".into()]),
            hint: Some(query::Surface::Cli),
        },
        QueryErr::Failed(LspErr::Protocol("bad".into())),
        QueryErr::Failed(LspErr::CommandSandbox),
        QueryErr::Failed(LspErr::MissingFile {
            path: "a.rs".into(),
            readings: "checkout root: a.rs".into(),
        }),
        QueryErr::Failed(LspErr::MissingColumn {
            path: "a.rs".into(),
            line: 1,
            item: None,
        }),
        QueryErr::Failed(LspErr::NameNotOnLine {
            path: "a.rs".into(),
            line: 1,
            name: "x".into(),
            text: "fn y()".into(),
        }),
        QueryErr::Failed(LspErr::NameRepeatsOnLine {
            path: "a.rs".into(),
            line: 1,
            name: "x".into(),
            columns: vec![1, 5],
        }),
    ];
    let mismatches: Vec<_> = errors
        .into_iter()
        .filter_map(|error| {
            let code = error.exit_code();
            let server_err = error.server_error().is_some();
            (matches!(code, 3 | 4) != server_err).then_some((code, server_err, error.to_string()))
        })
        .collect();
    assert_eq!(mismatches, Vec::<(i32, bool, String)>::new());
}

#[test]
fn batch_classification_fails_only_when_every_target_hits_a_server_condition() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(root.join("b.rs"), "fn b() {}\n").unwrap();
    std::fs::write(root.join("readme.md"), "plain\n").unwrap();
    std::fs::write(root.join("n1.md"), "`a.rs::a`\n").unwrap();
    std::fs::write(root.join("n2.md"), "`b.rs::b`\n").unwrap();
    std::fs::write(root.join("verdict1.md"), "`missing1.rs:1`\n").unwrap();
    std::fs::write(root.join("verdict2.md"), "`missing2.rs:1`\n").unwrap();
    let rust_cfg: crate::config::LspServerConfig = serde_json::from_value(serde_json::json!({
        "command": ["stub"], "extensions": ["rs"], "root-markers": []
    }))
    .unwrap();
    let context = QueryContext {
        root: root.to_owned(),
        folder: PathBuf::new(),
        dir: root.to_owned(),
        entries: vec![],
        servers: BTreeMap::from([("rust".into(), rust_cfg)]),
        held_servers: BTreeMap::new(),
        usage: None,
        server: None,
        surface: query::Surface::Mcp,
    };

    let mut query_all_text = String::new();
    let query_all = query(
        &context,
        Verb::Def,
        &["a.rs:1:1".into(), "b.rs:1:1".into()],
        false,
        query::ListOptions::default(),
        |chunk| {
            query_all_text.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    let mut query_mixed_text = String::new();
    let query_mixed = query(
        &context,
        Verb::Def,
        &["a.rs:1:1".into(), "readme.md:1:1".into()],
        false,
        query::ListOptions::default(),
        |chunk| {
            query_mixed_text.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();

    let mut check_all_text = String::new();
    let check_all = check(
        &context,
        &[PathBuf::from("n1.md"), PathBuf::from("n2.md")],
        false,
        false,
        |chunk| {
            check_all_text.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    let mut check_mixed_text = String::new();
    let check_mixed = check(
        &context,
        &[PathBuf::from("verdict1.md"), PathBuf::from("n1.md")],
        false,
        false,
        |chunk| {
            check_mixed_text.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    let mut check_verdicts_text = String::new();
    let check_verdicts = check(
        &context,
        &[PathBuf::from("verdict1.md"), PathBuf::from("verdict2.md")],
        false,
        false,
        |chunk| {
            check_verdicts_text.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();

    let show_all = show(&context, &["a.rs::a".into(), "b.rs::b".into()], false).unwrap();
    let show_mixed_ok = show(&context, &["a.rs::a".into(), "b.rs:1".into()], false).unwrap();
    let show_mixed_verdict =
        show(&context, &["missing.rs:1".into(), "a.rs::a".into()], false).unwrap();
    let show_verdicts = show(
        &context,
        &["missing1.rs:1".into(), "missing2.rs:1".into()],
        false,
    )
    .unwrap();
    let show_lone_verdict = show(&context, &["missing1.rs:1".into()], false).unwrap();

    assert_eq!(
        (
            query_all.error.is_none(),
            query_all.code,
            query_all.failure_text(&query_all_text),
            query_mixed.failure_text(&query_mixed_text).is_some(),
        ),
        (true, 3, Some(query_all_text.trim_end().to_owned()), false)
    );
    assert_eq!(
        (
            check_all.error.is_none(),
            check_all.code,
            check_all.failure_text(&check_all_text),
            check_mixed.failure_text(&check_mixed_text).is_some(),
            check_verdicts.failure_text(&check_verdicts_text).is_some(),
        ),
        (
            true,
            3,
            Some(check_all_text.trim_end().to_owned()),
            false,
            false,
        )
    );
    assert_eq!(
        (
            show_all.code,
            show_all.error,
            show_mixed_ok.error.is_some(),
            show_mixed_verdict.error.is_some(),
            show_verdicts.error.is_some(),
            show_lone_verdict.error.is_some(),
        ),
        (
            3,
            Some(show_all.text.trim_end().to_owned()),
            false,
            false,
            false,
            true,
        )
    );
}

#[test]
fn show_lone_anchor_with_multiple_failing_blocks_stays_text() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    struct RemoveDir(PathBuf);
    impl Drop for RemoveDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(root.join("a.rs"), "fn dup() {}\n").unwrap();
    std::fs::write(root.join("one.md"), "first\n").unwrap();
    std::fs::write(root.join("two.md"), "second\n").unwrap();

    let directory = registry::directory(&root, "rust").unwrap();
    std::fs::create_dir_all(&directory).unwrap();
    let _cleanup = RemoveDir(directory.clone());
    let listener = UnixListener::bind(directory.join("sock")).unwrap();

    let a_uri = url::Url::from_file_path(root.join("a.rs"))
        .unwrap()
        .to_string();
    let one_uri = url::Url::from_file_path(root.join("one.md"))
        .unwrap()
        .to_string();
    let two_uri = url::Url::from_file_path(root.join("two.md"))
        .unwrap()
        .to_string();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server_stop = stop.clone();
    let server = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        while !server_stop.load(std::sync::atomic::Ordering::Relaxed) {
            let (mut stream, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(_) => break,
            };
            stream.set_nonblocking(false).unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            let reply = match (req["op"].as_str(), req["method"].as_str()) {
                (Some("hello"), _) => serde_json::json!({"ok": true, "nonce": "test"}),
                (Some("query"), Some("workspace/symbol")) => serde_json::json!({
                    "nonce": "test",
                    "result": [{
                        "name": "Dup",
                        "kind": 12,
                        "location": {
                            "uri": a_uri,
                            "range": {
                                "start": {"line": 0, "character": 0},
                                "end": {"line": 0, "character": 3}
                            }
                        }
                    }]
                }),
                (Some("query"), Some("textDocument/definition")) => serde_json::json!({
                    "nonce": "test",
                    "result": [
                        {
                            "uri": one_uri,
                            "range": {
                                "start": {"line": 0, "character": 0},
                                "end": {"line": 0, "character": 1}
                            }
                        },
                        {
                            "uri": two_uri,
                            "range": {
                                "start": {"line": 0, "character": 0},
                                "end": {"line": 0, "character": 1}
                            }
                        }
                    ]
                }),
                other => panic!("unexpected broker request: {other:?}"),
            };
            writeln!(stream, "{reply}").unwrap();
        }
    });

    let rust_cfg: crate::config::LspServerConfig = serde_json::from_value(serde_json::json!({
        "command": ["stub"], "extensions": ["rs"], "root-markers": []
    }))
    .unwrap();
    let pid = std::process::id();
    let mut live = entry(&root.display().to_string(), "rust", State::Ready);
    live.nonce = "test".into();
    live.broker_pid = pid;
    live.broker_start_token = crate::proc::process_start_token(pid).unwrap();
    let context = QueryContext {
        root: root.clone(),
        folder: PathBuf::new(),
        dir: root,
        entries: vec![live],
        servers: BTreeMap::from([("rust".into(), rust_cfg)]),
        held_servers: BTreeMap::new(),
        usage: None,
        server: None,
        surface: query::Surface::Mcp,
    };

    let shown = show(&context, &["Dup".into()], false).unwrap();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    server.join().unwrap();

    assert_eq!(
        shown.code, 3,
        "both blocks are unchecked (exit 3): {}",
        shown.text
    );
    assert!(
        shown.text.contains("one.md:1:1  unchecked")
            && shown.text.contains("two.md:1:1  unchecked"),
        "expected two failing blocks from the lone anchor: {}",
        shown.text
    );
    assert_eq!(
        shown.error, None,
        "a lone anchor producing several failing blocks must stay text (not MCP Failure)"
    );
}

#[test]
fn columnless_outline_server_error_records_no_usage_and_next_target_replays_it() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};

    struct RemoveDir(PathBuf);
    impl Drop for RemoveDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("a.rs"), "fn work() {}\n").unwrap();

    let workspace = crate::workspace::WorkspaceResolver::resolve(&root, None).unwrap();
    let paths =
        crate::disk::paths::StatePaths::for_project_root_under(&root, &root.join("home")).unwrap();
    crate::workspace::record::write(
        &paths,
        &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
    )
    .unwrap();

    let directory = registry::directory(&root, "rust").unwrap();
    std::fs::create_dir_all(&directory).unwrap();
    let _cleanup = RemoveDir(directory.clone());
    let listener = UnixListener::bind(directory.join("sock")).unwrap();

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server_stop = stop.clone();
    let methods = Arc::new(Mutex::new(Vec::<String>::new()));
    let server_methods = methods.clone();
    let server = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        while !server_stop.load(std::sync::atomic::Ordering::Relaxed) {
            let (mut stream, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(_) => break,
            };
            stream.set_nonblocking(false).unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            let reply = match (req["op"].as_str(), req["method"].as_str()) {
                (Some("hello"), _) => serde_json::json!({"ok": true, "nonce": "test"}),
                (Some("query"), Some(method)) => {
                    server_methods.lock().unwrap().push(method.to_owned());
                    serde_json::json!({"nonce": "test", "indexing": {"elapsed_ms": 12_000}})
                }
                other => panic!("unexpected broker request: {other:?}"),
            };
            writeln!(stream, "{reply}").unwrap();
        }
    });

    let rust_cfg: crate::config::LspServerConfig = serde_json::from_value(serde_json::json!({
        "command": ["stub"], "extensions": ["rs"], "root-markers": []
    }))
    .unwrap();
    let pid = std::process::id();
    let mut live = entry(&root.display().to_string(), "rust", State::Ready);
    live.nonce = "test".into();
    live.broker_pid = pid;
    live.broker_start_token = crate::proc::process_start_token(pid).unwrap();
    let context = QueryContext {
        root: root.clone(),
        folder: PathBuf::new(),
        dir: root,
        entries: vec![live],
        servers: BTreeMap::from([("rust".into(), rust_cfg)]),
        held_servers: BTreeMap::new(),
        usage: Some(usage::Log::new(&paths)),
        server: None,
        surface: query::Surface::Cli,
    };

    let ask = |targets: &[String]| {
        let mut text = String::new();
        let answered = query(
            &context,
            Verb::Def,
            targets,
            false,
            query::ListOptions::default(),
            |chunk| {
                text.push_str(chunk);
                Ok(())
            },
        )
        .unwrap();
        (answered, text)
    };
    ask(&["a.rs:1".into()]);
    assert_eq!(
        usage::Log::new(&paths).read().total,
        usage::Counts::default()
    );
    let (answered, text) = ask(&["a.rs:1".into(), "a.rs:1:1".into()]);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    server.join().unwrap();

    assert_eq!(
        *methods.lock().unwrap(),
        vec!["textDocument/documentSymbol"; 2]
    );
    assert_eq!(answered.code, 4, "{text}");
    assert!(
        text.contains("==> a.rs:1 <==\nerror: ")
            && text.contains("==> a.rs:1:1 <==\nerror: rust still indexing after 12s"),
        "{text}"
    );
    let snapshot = usage::Log::new(&paths).read();
    assert_eq!(
        snapshot.total,
        usage::Counts {
            answered: 0,
            failed: 1
        }
    );
    let (usage_path, _) = paths.lsp_usage_paths();
    let rows: Vec<serde_json::Value> = std::fs::read_to_string(usage_path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["kind"], "def");
    assert_eq!(rows[0]["outcome"], "indexing");
}

fn entry(root: &str, server: &str, state: State) -> registry::Entry {
    registry::Entry {
        kind: None,
        editor_check_on_save: None,
        root: root.into(),
        project: None,
        server: server.into(),
        nonce: String::new(),
        broker_pid: 1,
        broker_start_token: String::new(),
        broker_build_id: None,
        server_pid: Some(2),
        server_start_token: None,
        state,
        started_at_ms: 0,
        ready_at_ms: None,
        estimate_bytes: 0,
        settings_hash: String::new(),
        request_count: 3,
        last_request_at_ms: None,
        peak_rss_kb: 4,
        restarts: 2,
        last_crash: None,
        leases: vec![],
        attached: vec![],
    }
}

fn check_test_context(root: &Path, with_rust_server: bool) -> QueryContext {
    let mut servers = BTreeMap::new();
    if with_rust_server {
        let rust_cfg: crate::config::LspServerConfig = serde_json::from_value(serde_json::json!({
            "command": ["stub"], "extensions": ["rs"], "root-markers": []
        }))
        .unwrap();
        servers.insert("rust".into(), rust_cfg);
    }
    QueryContext {
        root: root.to_owned(),
        folder: PathBuf::new(),
        dir: root.to_owned(),
        entries: vec![],
        servers,
        held_servers: BTreeMap::new(),
        usage: None,
        server: None,
        surface: query::Surface::Mcp,
    }
}

fn init_git_repo(root: &Path) {
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn check_directory_expands_direct_markdown_files_in_name_order() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    init_git_repo(root);
    std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(root.join("linked_target.md"), "`a.rs:1`\n").unwrap();

    let notes = root.join("notes");
    std::fs::create_dir_all(notes.join("sub")).unwrap();
    std::fs::create_dir_all(notes.join("sub.md")).unwrap();
    for (rel, body) in [
        ("z.md", "`a.rs:1`\n"),
        ("a.md", "`a.rs:1`\n"),
        (".hidden.md", "`a.rs:1`\n"),
        (".md", "`missing.rs:1`\n"),
        ("UPPER.MD", "`missing.rs:1`\n"),
        ("run.json", "{}\n"),
        ("sub/nested.md", "`missing.rs:1`\n"),
        ("sub.md/inside.md", "`missing.rs:1`\n"),
    ] {
        std::fs::write(notes.join(rel), body).unwrap();
    }
    std::os::unix::fs::symlink(root.join("linked_target.md"), notes.join("link.md")).unwrap();
    std::os::unix::fs::symlink(root.join("nonexistent.md"), notes.join("broken.md")).unwrap();
    std::os::unix::fs::symlink(notes.join("sub"), notes.join("dirlink.md")).unwrap();

    let archive = tempfile::tempdir().unwrap();
    std::fs::write(archive.path().join("b.md"), "`a.rs:1`\n").unwrap();
    std::fs::write(archive.path().join("a.md"), "`a.rs:1`\n").unwrap();
    std::fs::write(archive.path().join("run.json"), "{}\n").unwrap();
    std::fs::create_dir_all(root.join(".rimz")).unwrap();
    std::os::unix::fs::symlink(archive.path(), root.join(".rimz/team")).unwrap();

    let context = check_test_context(root, false);
    for arg in ["notes", "notes/"] {
        let mut text = String::new();
        let answered = check(&context, &[PathBuf::from(arg)], true, false, |chunk| {
            text.push_str(chunk);
            Ok(())
        })
        .unwrap();
        assert_eq!(answered.code, 0, "{arg}: {text}");
        assert!(answered.error.is_none(), "{arg}: {:?}", answered.error);
        assert_eq!(answered.failure_text(&text), None);
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        let reported: Vec<&str> = parsed
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["notes"].as_str().unwrap())
            .collect();
        assert_eq!(
            reported,
            vec![
                "notes/.hidden.md",
                "notes/a.md",
                "notes/link.md",
                "notes/z.md"
            ]
        );
        assert!(
            parsed
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["exit"] == 0)
        );
    }

    let mut team_text = String::new();
    let team_answered = check(
        &context,
        &[PathBuf::from(".rimz/team/")],
        true,
        false,
        |chunk| {
            team_text.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(team_answered.code, 0, "{team_text}");
    assert!(team_answered.error.is_none());
    let team_parsed: serde_json::Value = serde_json::from_str(&team_text).unwrap();
    let team_reported: Vec<&str> = team_parsed
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["notes"].as_str().unwrap())
        .collect();
    assert_eq!(team_reported, vec![".rimz/team/a.md", ".rimz/team/b.md"]);
}

#[test]
fn check_directory_empty_and_single_file_shapes_and_mcp_failures() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    init_git_repo(root);
    std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
    std::fs::create_dir_all(root.join("empty")).unwrap();
    std::fs::create_dir_all(root.join("empty_two")).unwrap();
    std::fs::create_dir_all(root.join("one_ok")).unwrap();
    std::fs::create_dir_all(root.join("one_server")).unwrap();
    std::fs::write(root.join("one_ok/only.md"), "`a.rs:1`\n").unwrap();
    std::fs::write(root.join("one_server/sym.md"), "`a.rs::a`\n").unwrap();
    std::fs::write(root.join("plain.md"), "`a.rs:1`\n").unwrap();

    let context = check_test_context(root, true);

    let mut empty_text = String::new();
    let empty_answered = check(
        &context,
        &[PathBuf::from("empty/")],
        false,
        false,
        |chunk| {
            empty_text.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(empty_answered.code, 0);
    assert!(empty_answered.error.is_none());
    assert!(empty_text.is_empty(), "{empty_text:?}");
    assert_eq!(empty_answered.failure_text(&empty_text), None);

    let mut empty_json = String::new();
    let empty_json_answered = check(&context, &[PathBuf::from("empty/")], true, false, |chunk| {
        empty_json.push_str(chunk);
        Ok(())
    })
    .unwrap();
    assert_eq!(empty_json_answered.code, 0);
    assert!(empty_json_answered.error.is_none());
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&empty_json).unwrap(),
        serde_json::json!([])
    );

    let mut two_empty_json = String::new();
    let two_empty_answered = check(
        &context,
        &[PathBuf::from("empty/"), PathBuf::from("empty_two/")],
        true,
        false,
        |chunk| {
            two_empty_json.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(two_empty_answered.code, 0);
    assert_eq!(two_empty_answered.failure_text(&two_empty_json), None);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&two_empty_json).unwrap(),
        serde_json::json!([])
    );

    let mut one_json = String::new();
    let one_answered = check(
        &context,
        &[PathBuf::from("one_ok/")],
        true,
        false,
        |chunk| {
            one_json.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(one_answered.code, 0);
    assert!(one_answered.error.is_none());
    let one_parsed: serde_json::Value = serde_json::from_str(&one_json).unwrap();
    assert_eq!(one_parsed.as_array().unwrap().len(), 1);
    assert_eq!(one_parsed[0]["notes"], "one_ok/only.md");
    assert_eq!(one_parsed[0]["exit"], 0);

    let mut plain_json = String::new();
    let plain_answered = check(
        &context,
        &[PathBuf::from("plain.md")],
        true,
        false,
        |chunk| {
            plain_json.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(plain_answered.code, 0);
    let plain_parsed: serde_json::Value = serde_json::from_str(&plain_json).unwrap();
    assert!(plain_parsed.is_object(), "{plain_parsed}");
    assert!(plain_parsed.get("exit").is_none());

    let mut one_err_text = String::new();
    let one_err_answered = check(
        &context,
        &[PathBuf::from("one_server/")],
        false,
        false,
        |chunk| {
            one_err_text.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(one_err_answered.code, 3);
    assert!(one_err_answered.error.is_none());
    assert!(
        one_err_text.starts_with("one_server/sym.md  error  "),
        "{one_err_text:?}"
    );
    assert_eq!(
        one_err_answered.failure_text(&one_err_text),
        Some(one_err_text.trim_end().to_owned())
    );

    let mut one_err_json = String::new();
    let one_err_json_answered = check(
        &context,
        &[PathBuf::from("one_server/")],
        true,
        false,
        |chunk| {
            one_err_json.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(one_err_json_answered.code, 3);
    assert!(one_err_json_answered.error.is_none());
    let one_err_parsed: serde_json::Value = serde_json::from_str(&one_err_json).unwrap();
    assert_eq!(one_err_parsed.as_array().unwrap().len(), 1);
    assert_eq!(one_err_parsed[0]["notes"], "one_server/sym.md");
    assert_eq!(one_err_parsed[0]["exit"], 3);
    assert!(one_err_parsed[0]["error"].as_str().is_some());
}

#[test]
fn check_directory_mixed_arguments_missing_paths_and_empty_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    init_git_repo(root);
    std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(root.join("first.md"), "`a.rs:1`\n").unwrap();
    std::fs::create_dir_all(root.join("dir")).unwrap();
    std::fs::write(root.join("dir/b.md"), "`missing.rs:1`\n").unwrap();
    std::fs::write(root.join("dir/a.md"), "`a.rs:1`\n").unwrap();
    std::fs::create_dir_all(root.join("empty")).unwrap();
    std::os::unix::fs::symlink(root.join("no_such_target"), root.join("broken_dir")).unwrap();

    let context = check_test_context(root, false);

    let mut mixed_json = String::new();
    let mixed = check(
        &context,
        &[
            PathBuf::from("first.md"),
            PathBuf::from("dir/"),
            PathBuf::from("missing/"),
            PathBuf::from("empty/"),
        ],
        true,
        false,
        |chunk| {
            mixed_json.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(mixed.code, 1);
    assert!(mixed.error.is_none());
    let parsed: serde_json::Value = serde_json::from_str(&mixed_json).unwrap();
    let entries: Vec<(&str, i64)> = parsed
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["notes"].as_str().unwrap(),
                item["exit"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        entries,
        vec![
            ("first.md", 0),
            ("dir/a.md", 0),
            ("dir/b.md", 7),
            ("missing/", 1),
        ]
    );
    assert!(parsed[3]["error"].as_str().unwrap().contains("missing/"));

    for bad in ["missing/", "broken_dir", ""] {
        let mut out = String::new();
        let answered = check(&context, &[PathBuf::from(bad)], false, false, |chunk| {
            out.push_str(chunk);
            Ok(())
        })
        .unwrap();
        let error = answered
            .error
            .as_ref()
            .unwrap_or_else(|| panic!("expected lone error for {bad:?}, got out={out:?}"));
        assert_eq!(error.exit_code(), 1, "{bad:?}: {error}");
        assert!(out.is_empty(), "{bad:?}: {out:?}");
    }

    let non_git = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(non_git.path().join("empty")).unwrap();
    let non_git_context = check_test_context(non_git.path(), false);
    let mut out = String::new();
    let answered = check(
        &non_git_context,
        &[PathBuf::from("empty/")],
        false,
        false,
        |chunk| {
            out.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    let error = answered.error.expect("unlistable checkout must fail");
    assert_eq!(error.exit_code(), 1);
    assert!(error.to_string().contains("cannot list checkout files"));
    assert!(out.is_empty());
}

#[cfg(unix)]
#[test]
fn check_directory_unreadable_dir_reports_error_and_continues() {
    use std::os::unix::fs::PermissionsExt;

    struct RestoreMode(PathBuf);
    impl Drop for RestoreMode {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    init_git_repo(root);
    std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(root.join("ok.md"), "`a.rs:1`\n").unwrap();
    let unreadable = root.join("unreadable");
    std::fs::create_dir_all(&unreadable).unwrap();
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
    let _restore = RestoreMode(unreadable.clone());
    if std::fs::read_dir(&unreadable).is_ok() {
        return;
    }

    let context = check_test_context(root, false);

    let mut mixed_json = String::new();
    let mixed = check(
        &context,
        &[PathBuf::from("unreadable/"), PathBuf::from("ok.md")],
        true,
        false,
        |chunk| {
            mixed_json.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(mixed.code, 1);
    assert!(mixed.error.is_none());
    let parsed: serde_json::Value = serde_json::from_str(&mixed_json).unwrap();
    assert_eq!(parsed.as_array().unwrap().len(), 2);
    assert_eq!(parsed[0]["notes"], "unreadable/");
    assert_eq!(parsed[0]["exit"], 1);
    assert!(
        parsed[0]["error"]
            .as_str()
            .unwrap()
            .starts_with("cannot read unreadable/: ")
    );
    assert_eq!(parsed[1]["notes"], "ok.md");
    assert_eq!(parsed[1]["exit"], 0);

    let mut lone_text = String::new();
    let lone = check(
        &context,
        &[PathBuf::from("unreadable/")],
        false,
        false,
        |chunk| {
            lone_text.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(lone.code, 1);
    assert!(lone.error.is_none());
    assert!(
        lone_text.starts_with("unreadable/  error  cannot read unreadable/: "),
        "{lone_text:?}"
    );
    assert_eq!(lone.failure_text(&lone_text), None);
}

#[test]
fn query_memoizes_failed_selection_across_targets() {
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let pid = std::process::id();
    let mut row = entry(&root.display().to_string(), "rust", State::Ready);
    row.broker_pid = pid;
    row.broker_start_token = crate::proc::process_start_token(pid).unwrap();
    let reg_dir = registry::directory(&root, "rust").unwrap();
    std::fs::create_dir_all(&reg_dir).unwrap();
    let _cleanup = Cleanup(reg_dir.clone());
    let sock = reg_dir.join("sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let accepts = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let accepts_bg = accepts.clone();
    let done_bg = done.clone();
    let server = std::thread::spawn(move || {
        while let Ok((stream, _)) = listener.accept() {
            if done_bg.load(Ordering::SeqCst) {
                break;
            }
            accepts_bg.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });

    let config: crate::config::LspServerConfig = serde_json::from_value(
        serde_json::json!({"command":["stub"],"extensions":["rs"],"root-markers":[]}),
    )
    .unwrap();
    let context = QueryContext {
        root: root.clone(),
        folder: PathBuf::new(),
        dir: root,
        entries: vec![row],
        servers: BTreeMap::from([("rust".into(), config)]),
        held_servers: BTreeMap::new(),
        usage: None,
        server: None,
        surface: query::Surface::Cli,
    };
    let targets = ["A", "B", "C"].map(str::to_owned);
    let answered = query(
        &context,
        Verb::Def,
        &targets,
        false,
        ListOptions::default(),
        |_| Ok(()),
    )
    .unwrap();
    done.store(true, Ordering::SeqCst);
    let _ = UnixStream::connect(&sock);
    server.join().unwrap();

    assert_eq!(answered.code, 3);
    assert_eq!(
        accepts.load(Ordering::SeqCst),
        1,
        "failed selection must be memoized across targets in invoke::query"
    );
}

#[test]
fn held_unconfigured_server_is_never_selected_for_file_or_symbol_queries() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let pid = std::process::id();
    let mut row = entry(&root.to_string_lossy(), "rust", State::Ready);
    row.broker_pid = pid;
    row.broker_start_token = crate::proc::process_start_token(pid).unwrap();
    row.kind = Some(crate::config::LspServerKind::RustAnalyzer);
    let refusal = crate::trust::HeldItemRefusal::direct(
        crate::trust::ItemId::new(crate::trust::ItemKind::Lsp, "rust"),
        crate::trust::ItemState::New,
        None,
        None,
    );
    let checkout = Checkout {
        root: root.clone(),
        project: root.clone(),
        entries: vec![row],
        servers: BTreeMap::new(),
        held_servers: BTreeMap::from([("rust".into(), refusal)]),
        machine: crate::config::MachineConfig::default(),
        runtime: crate::RuntimePaths::for_project_root(&root).unwrap(),
    };
    let reconciled = checkout.reconcile_and_revive().unwrap();
    assert!(
        reconciled.entries.is_empty(),
        "held unconfigured row must be dropped before selection: {:?}",
        reconciled.entries
    );
    for path in [Some(Path::new("src/lib.rs")), None] {
        let error = query::select(
            &root,
            &reconciled.entries,
            &reconciled.servers,
            None,
            path,
            Some(query::Surface::Cli),
        )
        .unwrap_err();
        assert!(
            matches!(
                error,
                QueryErr::Server(query::ServerErr::Unavailable {
                    reason: query::UnavailableReason::NoneConfigured,
                    ..
                })
            ),
            "held server must never be selected for {path:?}: {error}"
        );
    }
}
