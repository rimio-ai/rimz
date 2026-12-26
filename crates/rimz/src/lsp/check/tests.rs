use super::*;
use serde_json::json;

pub(super) fn test_query_context(
    root: &Path,
    entries: Vec<registry::Entry>,
    servers: BTreeMap<String, crate::config::LspServerConfig>,
    server: Option<&str>,
    usage: Option<super::super::usage::Log>,
) -> QueryContext {
    QueryContext {
        root: root.to_owned(),
        entries,
        servers,
        held_servers: BTreeMap::new(),
        usage,
        folder: PathBuf::new(),
        dir: PathBuf::from("."),
        server: server.map(str::to_owned),
        surface: query::Surface::Cli,
    }
}

impl<'a> Context<'a> {
    pub(super) fn for_test(
        query: &'a QueryContext,
        files: Vec<PathBuf>,
        outlines: BTreeMap<PathBuf, FileOutline>,
        usage_kind: &'static str,
        server_hint: Option<query::Surface>,
    ) -> Self {
        Self {
            query,
            asker: Asker::new(query, usage_kind, server_hint),
            files,
            outlines,
        }
    }
}

fn usage_room(root: &Path) -> (crate::disk::paths::StatePaths, super::super::usage::Log) {
    let workspace = crate::workspace::WorkspaceResolver::resolve(root, None).unwrap();
    let paths =
        crate::disk::paths::StatePaths::for_project_root_under(root, &root.join("home")).unwrap();
    crate::workspace::record::write(
        &paths,
        &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
    )
    .unwrap();
    let log = super::super::usage::Log::new(&paths);
    (paths, log)
}

#[test]
fn outline_usage_counts_each_asked_file_once_and_skips_selection_failures() {
    for kind in ["show", "check"] {
        let root = tempfile::tempdir().unwrap();
        let (paths, usage) = usage_room(root.path());
        let servers = BTreeMap::from([(
            "rust".into(),
            serde_json::from_value(json!({
                "command":["stub"], "extensions":["rs"], "root-markers":[]
            }))
            .unwrap(),
        )]);
        let entries: Vec<registry::Entry> = vec![
            serde_json::from_value(json!({
                "root":root.path(), "server":"rust", "nonce":"test",
                "broker_pid":0, "broker_start_token":"unused", "state":"ready",
                "started_at_ms":0,"estimate_bytes":0,"settings_hash":"",
                "request_count":0,"peak_rss_kb":0,"leases":[]
            }))
            .unwrap(),
        ];
        let query = test_query_context(
            root.path(),
            entries.clone(),
            servers,
            None,
            Some(super::super::usage::Log::new(&paths)),
        );
        let mut context = Context::for_test(&query, vec![], BTreeMap::new(), kind, None);
        context
            .outline_with(
                Path::new("one.rs"),
                |_| Ok(entries[0].clone()),
                |_, _| {
                    Ok(query::Output::Answer {
                        result: json!([]),
                        document_uri: None,
                    })
                },
            )
            .unwrap();
        context
            .outline_with(
                Path::new("one.rs"),
                |_| panic!("reuse the file outline"),
                |_, _| panic!("reuse the file outline"),
            )
            .unwrap();
        assert_eq!(usage.read().total.answered, 1);
        let selections = std::cell::Cell::new(0);
        for path in ["unselected.rs", "also-unselected.rs"] {
            context
                .outline_with(
                    Path::new(path),
                    |_| {
                        selections.set(selections.get() + 1);
                        Err(query::ServerErr::Unavailable {
                            root: root.path().into(),
                            reason: query::UnavailableReason::Crashed,
                        }
                        .into())
                    },
                    |_, _| panic!("selection failed"),
                )
                .err()
                .unwrap();
        }
        assert_eq!(selections.get(), 1, "selection failures are memoized");
        assert_eq!(usage.read().total.failed, 0);
        let (path, _) = paths.lsp_usage_paths();
        let row: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(row["kind"], kind);
        assert_eq!(row["outcome"], "empty");
    }
}

#[test]
fn outline_asks_named_unconfigured_running_server_and_keeps_configured_extension_gate() {
    let root = tempfile::tempdir().unwrap();
    let entry: registry::Entry = serde_json::from_value(json!({
        "root": root.path(), "server": "rust", "nonce": "test",
        "broker_pid": 0, "broker_start_token": "unused", "state": "ready",
        "started_at_ms": 0, "estimate_bytes": 0, "settings_hash": "",
        "request_count": 0, "peak_rss_kb": 0, "leases": []
    }))
    .unwrap();
    let unconfigured = test_query_context(
        root.path(),
        vec![entry.clone()],
        BTreeMap::new(),
        Some("rust"),
        None,
    );
    let mut context = Context::for_test(&unconfigured, vec![], BTreeMap::new(), "show", None);
    let outline = context
        .outline_with(
            Path::new("src/lib.rs"),
            |_| Ok(entry.clone()),
            |_, _| {
                Ok(query::Output::Answer {
                    result: json!([]),
                    document_uri: None,
                })
            },
        )
        .unwrap();
    assert!(
        outline.is_some(),
        "named running server removed from config must still answer outline"
    );

    let configured_servers = BTreeMap::from([(
        "rust".into(),
        serde_json::from_value(json!({
            "command": ["stub"], "extensions": ["rs"], "root-markers": []
        }))
        .unwrap(),
    )]);
    let configured = test_query_context(
        root.path(),
        vec![entry.clone()],
        configured_servers,
        Some("rust"),
        None,
    );
    let mut configured_context =
        Context::for_test(&configured, vec![], BTreeMap::new(), "show", None);
    assert!(
        configured_context
            .outline_with(
                Path::new("app.py"),
                |_| panic!("configured extension gate must still reject app.py"),
                |_, _| panic!("configured extension gate must still reject app.py"),
            )
            .unwrap()
            .is_none()
    );
}

#[test]
fn definitions_memoizes_failed_selection_across_targets() {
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
    let entry: registry::Entry = serde_json::from_value(json!({
        "root": root, "server": "rust", "nonce": "test",
        "broker_pid": pid,
        "broker_start_token": crate::proc::process_start_token(pid).unwrap(),
        "state": "ready", "started_at_ms": 0, "estimate_bytes": 0,
        "settings_hash": "", "request_count": 0, "peak_rss_kb": 0, "leases": []
    }))
    .unwrap();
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

    let servers = BTreeMap::from([(
        "rust".into(),
        serde_json::from_value(json!({
            "command": ["stub"], "extensions": ["rs"], "root-markers": []
        }))
        .unwrap(),
    )]);
    let query = test_query_context(&root, vec![entry], servers, None, None);
    let mut context = Context::for_test(&query, vec![], BTreeMap::new(), "show", None);
    assert_eq!(context.definitions("Foo").err().unwrap().exit_code(), 3);
    assert_eq!(context.definitions("Bar").err().unwrap().exit_code(), 3);
    done.store(true, Ordering::SeqCst);
    let _ = UnixStream::connect(&sock);
    server.join().unwrap();

    assert_eq!(
        accepts.load(Ordering::SeqCst),
        1,
        "failed selection must be memoized across Context::definitions calls"
    );
}

#[test]
fn outline_requests_stop_after_server_failure() {
    let root = tempfile::tempdir().unwrap();
    let (paths, usage) = usage_room(root.path());
    let mut servers = BTreeMap::from([(
        "rust".into(),
        serde_json::from_value(json!({
            "command": ["stub"], "extensions": ["rs", "shared"], "root-markers": []
        }))
        .unwrap(),
    )]);
    servers.insert(
        "other".into(),
        serde_json::from_value(json!({
            "command": ["stub"], "extensions": ["shared"], "root-markers": []
        }))
        .unwrap(),
    );
    let entry: registry::Entry = serde_json::from_value(json!({
        "root":"/checkout", "server":"rust", "nonce":"test",
        "broker_pid":std::process::id(),
        "broker_start_token":crate::proc::process_start_token(std::process::id()).unwrap(),
        "state":"ready", "started_at_ms":0, "estimate_bytes":0,
        "settings_hash":"", "request_count":0, "peak_rss_kb":0, "leases":[]
    }))
    .unwrap();
    let mut other = entry.clone();
    other.server = "other".into();
    let entries = [entry, other];
    let mut counts = Vec::new();
    for code in [3, 4, 1, 8, 9, 10] {
        let before = usage.read().total.failed;
        let query = test_query_context(
            Path::new("/checkout"),
            entries.to_vec(),
            servers.clone(),
            None,
            Some(super::super::usage::Log::new(&paths)),
        );
        let mut context = Context::for_test(&query, Vec::new(), BTreeMap::new(), "check", None);
        let mut requests = 0;
        let mut errors = Vec::new();
        for file in ["first.rs", "second.rs"] {
            let error = context
                .outline_with(
                    Path::new(file),
                    |_| Ok(entries[0].clone()),
                    |_, requested| {
                        assert_eq!(requested, Path::new(file));
                        requests += 1;
                        Err(match code {
                            3 => query::ServerErr::Unavailable {
                                root: "/checkout".into(),
                                reason: query::UnavailableReason::Crashed,
                            }
                            .into(),
                            4 => query::ServerErr::Indexing {
                                server: "rust".into(),
                                seconds: 110,
                            }
                            .into(),
                            8 => query::ServerErr::MemoryShort {
                                root: "/checkout".into(),
                                server: "rust".into(),
                                shortfall: None,
                            }
                            .into(),
                            9 => query::ServerErr::MemoryPressure {
                                root: "/checkout".into(),
                                server: "rust".into(),
                            }
                            .into(),
                            10 => query::ServerErr::Unanswered {
                                server: "rust".into(),
                                seconds: 60,
                            }
                            .into(),
                            _ => LspErr::Protocol("bad outline".into()).into(),
                        })
                    },
                )
                .err()
                .unwrap();
            assert_eq!(error.exit_code(), if code >= 8 { 4 } else { code });
            errors.push(error.to_string());
        }
        assert_eq!(errors[0], errors[1]);
        assert_eq!(usage.read().total.failed, before + 2);
        counts.push(requests);
        let error = context
            .outline_with(
                Path::new("ambiguous.shared"),
                |_| Err(LspErr::Configuration("multiple language servers".into()).into()),
                |_, _| panic!("ambiguous server selection must not issue an outline request"),
            )
            .err()
            .unwrap();
        assert_eq!(error.exit_code(), 1);
    }
    assert_eq!(counts, [1, 1, 2, 1, 1, 1]);
}

#[test]
fn outline_gate_ignores_non_navigating_servers_for_implicit_checks_and_honors_named_ones() {
    let py_entry = |server: &str, kind: Option<crate::config::LspServerKind>| -> registry::Entry {
        serde_json::from_value(json!({
            "kind": kind,
            "root": "/checkout",
            "server": server,
            "nonce": "test",
            "broker_pid": 0,
            "broker_start_token": "unused",
            "state": "ready",
            "started_at_ms": 0,
            "estimate_bytes": 0,
            "settings_hash": "",
            "request_count": 0,
            "peak_rss_kb": 0,
            "leases": []
        }))
        .unwrap()
    };
    let ruff_cfg: crate::config::LspServerConfig = serde_json::from_value(json!({
        "command": ["ruff", "server"], "extensions": ["py"], "root-markers": []
    }))
    .unwrap();
    let ty_cfg: crate::config::LspServerConfig = serde_json::from_value(json!({
        "command": ["ty", "server"], "extensions": ["py"], "root-markers": []
    }))
    .unwrap();

    let ruff_only_servers = BTreeMap::from([("ruff".into(), ruff_cfg.clone())]);
    let ruff_only_entries = [py_entry("ruff", Some(crate::config::LspServerKind::Ruff))];
    let ruff_only_query = test_query_context(
        Path::new("/checkout"),
        ruff_only_entries.to_vec(),
        ruff_only_servers.clone(),
        None,
        None,
    );
    let mut context = Context::for_test(&ruff_only_query, vec![], BTreeMap::new(), "check", None);
    let ruff_alone_implicit = context
        .outline_with(
            Path::new("app.py"),
            |_| panic!("ruff alone must be unchecked before selecting"),
            |_, _| panic!("ruff alone must not request an outline"),
        )
        .unwrap()
        .is_none();

    let named_query = test_query_context(
        Path::new("/checkout"),
        ruff_only_entries.to_vec(),
        ruff_only_servers,
        Some("ruff"),
        None,
    );
    let mut named_context = Context::for_test(&named_query, vec![], BTreeMap::new(), "check", None);
    let named_ruff_reached = named_context
        .outline_with(
            Path::new("app.py"),
            |_| Ok(ruff_only_entries[0].clone()),
            |selected, _| {
                assert_eq!(selected.server, "ruff");
                Ok(query::Output::Answer {
                    result: json!([]),
                    document_uri: None,
                })
            },
        )
        .unwrap()
        .is_some();

    let both_servers = BTreeMap::from([("ruff".into(), ruff_cfg), ("ty".into(), ty_cfg)]);
    let mut replay_counts = Vec::new();
    for ruff_kind in [Some(crate::config::LspServerKind::Ruff), None] {
        let entries = [
            py_entry("ruff", ruff_kind),
            py_entry("ty", Some(crate::config::LspServerKind::Ty)),
        ];
        let query = test_query_context(
            Path::new("/checkout"),
            entries.to_vec(),
            both_servers.clone(),
            None,
            None,
        );
        let mut context = Context::for_test(&query, vec![], BTreeMap::new(), "check", None);
        let mut selects = 0;
        for file in ["first.py", "second.py"] {
            let err = context
                .outline_with(
                    Path::new(file),
                    |_| {
                        selects += 1;
                        Ok(entries[1].clone())
                    },
                    |_, _| {
                        Err(query::ServerErr::Indexing {
                            server: "ty".into(),
                            seconds: 30,
                        }
                        .into())
                    },
                )
                .err()
                .unwrap();
            assert_eq!(err.exit_code(), 4);
        }
        replay_counts.push(selects);
    }

    assert_eq!(
        (ruff_alone_implicit, named_ruff_reached, replay_counts),
        (true, true, vec![1, 1])
    );
}

#[test]
fn outline_gate_skips_uncovered_extensions_even_when_a_server_is_named() {
    let rust_entry: registry::Entry = serde_json::from_value(json!({
        "kind": "rust-analyzer",
        "root": "/checkout",
        "server": "rust",
        "nonce": "test",
        "broker_pid": 0,
        "broker_start_token": "unused",
        "state": "ready",
        "started_at_ms": 0,
        "estimate_bytes": 0,
        "settings_hash": "",
        "request_count": 0,
        "peak_rss_kb": 0,
        "leases": []
    }))
    .unwrap();
    let rust_cfg: crate::config::LspServerConfig = serde_json::from_value(json!({
        "command": ["rust-analyzer"], "extensions": ["rs"], "root-markers": []
    }))
    .unwrap();
    let servers = BTreeMap::from([("rust".into(), rust_cfg)]);
    let entries = [rust_entry];
    let query = test_query_context(
        Path::new("/checkout"),
        entries.to_vec(),
        servers,
        Some("rust"),
        None,
    );
    let mut context = Context::for_test(
        &query,
        vec![],
        BTreeMap::new(),
        "show",
        Some(query::Surface::Cli),
    );
    let result = context
        .outline_with(
            Path::new("README.md"),
            |_| panic!("named server must not be selected for an uncovered extension"),
            |_, _| panic!("named server must not request an outline for an uncovered extension"),
        )
        .unwrap();
    assert!(result.is_none());
}

#[test]
fn outline_gate_for_named_server_checks_only_that_servers_extensions() {
    let rust_entry: registry::Entry = serde_json::from_value(json!({
        "kind": "rust-analyzer",
        "root": "/checkout",
        "server": "rust",
        "nonce": "test",
        "broker_pid": 0,
        "broker_start_token": "unused",
        "state": "ready",
        "started_at_ms": 0,
        "estimate_bytes": 0,
        "settings_hash": "",
        "request_count": 0,
        "peak_rss_kb": 0,
        "leases": []
    }))
    .unwrap();
    let rust_cfg: crate::config::LspServerConfig = serde_json::from_value(json!({
        "command": ["rust-analyzer"], "extensions": ["rs"], "root-markers": []
    }))
    .unwrap();
    for sibling_cmd in [["ty", "server"], ["ruff", "server"]] {
        let sibling_cfg: crate::config::LspServerConfig = serde_json::from_value(json!({
            "command": sibling_cmd, "extensions": ["py"], "root-markers": []
        }))
        .unwrap();
        let servers = BTreeMap::from([
            ("rust".into(), rust_cfg.clone()),
            ("py".into(), sibling_cfg),
        ]);
        let entries = [rust_entry.clone()];
        let query = test_query_context(
            Path::new("/checkout"),
            entries.to_vec(),
            servers,
            Some("rust"),
            None,
        );
        let mut context = Context::for_test(
            &query,
            vec![],
            BTreeMap::new(),
            "show",
            Some(query::Surface::Cli),
        );
        let result = context
            .outline_with(
                Path::new("app.py"),
                |_| panic!("named rust server must not be selected when only sibling covers .py"),
                |_, _| panic!("named rust server must not request outline for sibling .py"),
            )
            .unwrap();
        assert!(result.is_none(), "sibling_cmd={sibling_cmd:?}");
    }
}

#[test]
fn fix_leaves_the_notes_alone_when_judging_fails() {
    let root = tempfile::tempdir().unwrap();
    let notes = root.path().join("notes.md");
    let servers = BTreeMap::from([(
        "rust".into(),
        serde_json::from_value(json!({
            "command": ["stub"], "extensions": ["rs"], "root-markers": []
        }))
        .unwrap(),
    )]);
    let query = test_query_context(root.path(), vec![], servers, None, None);
    let context = || {
        Context::for_test(
            &query,
            vec!["a.rs".into(), "gone.txt".into()],
            BTreeMap::from([(
                "a.rs".into(),
                FileOutline {
                    nodes: fixed_symbols(),
                    dirty: false,
                },
            )]),
            "check",
            None,
        )
    };
    let stale = "`a.rs::Type ~4-5`";
    let source = format!("{stale} `gone.txt:1`");
    std::fs::write(&notes, &source).unwrap();
    let error = check_file(&notes, &mut context(), true).err().unwrap();
    assert_eq!(error.exit_code(), 1);
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), source);

    std::fs::write(&notes, stale).unwrap();
    let report = check_file(&notes, &mut context(), true).unwrap();
    assert_eq!(report.fixes.map(|fixes| fixes.len()), Some(1));
    assert_eq!(
        std::fs::read_to_string(&notes).unwrap(),
        "`a.rs::Type ~1-3`"
    );
}

#[test]
fn fix_reports_inside_hints_without_rewriting_them() {
    let root = tempfile::tempdir().unwrap();
    let notes = root.path().join("notes.md");
    let servers = BTreeMap::from([(
        "rust".into(),
        serde_json::from_value(json!({
            "command": ["stub"], "extensions": ["rs"], "root-markers": []
        }))
        .unwrap(),
    )]);
    let query = test_query_context(root.path(), vec![], servers, None, None);
    let mut context = Context::for_test(
        &query,
        vec!["a.rs".into()],
        BTreeMap::from([(
            "a.rs".into(),
            FileOutline {
                nodes: fixed_symbols(),
                dirty: false,
            },
        )]),
        "check",
        None,
    );
    let source = "`a.rs::Type::method` (~15)\n`a.rs::Type::method ~4-5`\n";
    let expected = "`a.rs::Type::method` (~15)\n`a.rs::Type::method ~11-16`\n";
    std::fs::write(&notes, source).unwrap();
    let fixed = check_file(&notes, &mut context, true).unwrap();
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), expected);
    assert_eq!(fixed.exit_code(), 7);
    assert_eq!(fixed.fixes.as_ref().unwrap().len(), 1);
    assert_eq!(fixed.fixes.as_ref().unwrap()[0].line, 2);
    let checked = check_file(&notes, &mut context, false).unwrap();
    assert_eq!(checked.exit_code(), 7);
    assert_eq!(
        serde_json::to_value(&fixed.anchors).unwrap(),
        serde_json::to_value(&checked.anchors).unwrap()
    );
    assert_eq!(
        serde_json::to_value(checked.anchors[0].status).unwrap(),
        "line-inside"
    );
    let again = check_file(&notes, &mut context, true).unwrap();
    assert_eq!(again.exit_code(), 7);
    assert!(again.fixes.unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), expected);
}

fn anchor(text: &str) -> Anchor {
    extract(&format!("`{text}`")).pop().unwrap()
}

fn rewrite_hints(source: &str, dirty: bool) -> String {
    rewrite_with(source, dirty).0
}

fn rewrite_with(source: &str, dirty: bool) -> (String, Vec<fix::Fix>) {
    rewrite_in(source, vec![("a.rs", Some(fixed_symbols()), dirty)])
}

fn fixed_symbols() -> Vec<Candidate> {
    let mut nodes = symbols();
    nodes[3].selection.start.line = 11;
    nodes[3].selection.start.character = 4;
    nodes
}

fn rewrite_in(
    source: &str,
    files: Vec<(&str, Option<Vec<Candidate>>, bool)>,
) -> (String, Vec<fix::Fix>) {
    let servers = BTreeMap::from([(
        "rust".into(),
        serde_json::from_value(json!({
            "command": ["stub"], "extensions": ["rs"], "root-markers": []
        }))
        .unwrap(),
    )]);
    let entry: registry::Entry = serde_json::from_value(json!({
        "root":"/checkout", "server":"rust", "nonce":"test",
        "broker_pid":0, "broker_start_token":"unused",
        "state":"ready", "started_at_ms":0, "estimate_bytes":0,
        "settings_hash":"", "request_count":0, "peak_rss_kb":0, "leases":[],
        "attached":[{"pid":0,"name":"test","since_ms":0,"open":files.iter()
            .filter(|(_, _, dirty)| *dirty)
            .map(|(path, ..)| json!({
                "uri":url::Url::from_file_path(Path::new("/checkout").join(path)).unwrap().to_string(),
                "owner":true,"dirty":true
            })).collect::<Vec<_>>()}]
    })).unwrap();
    let query = test_query_context(Path::new("/checkout"), vec![entry], servers, None, None);
    let mut context = Context::for_test(
        &query,
        files.iter().map(|(path, ..)| path.into()).collect(),
        files
            .into_iter()
            .filter_map(|(path, nodes, dirty)| {
                nodes.map(|nodes| (path.into(), FileOutline { nodes, dirty }))
            })
            .collect(),
        "check",
        None,
    );
    let rewritten = fix::rewrite(source, &mut context).unwrap();
    assert_eq!(
        extract(&rewritten.0).len(),
        extract(source).len(),
        "a rewrite keeps every anchor an anchor: {}",
        rewritten.0
    );
    rewritten
}

fn complete(source: &str, dirty: [bool; 3], twice: bool) -> (String, Vec<fix::Fix>) {
    let other = || outline(json!([node("Other", 23, 0, 2, json!([]))])).unwrap();
    let elsewhere = outline(json!([node(
        "impl Type",
        19,
        199,
        230,
        json!([node("method", 6, 200, 205, json!([]))])
    )]))
    .unwrap();
    let files = vec![
        ("one/lib.rs", Some(other()), dirty[0]),
        ("two/lib.rs", Some(fixed_symbols()), dirty[1]),
        (
            "three/lib.rs",
            Some(if twice { elsewhere } else { other() }),
            dirty[2],
        ),
    ];
    rewrite_in(source, files)
}

#[test]
fn fix_completes_a_short_path_one_file_defines() {
    let clean = [false; 3];
    for (source, expected) in [
        ("`lib.rs::Type::method`", "`two/lib.rs::Type::method`"),
        (
            "`lib.rs::Type::method ~90`",
            "`two/lib.rs::Type::method ~11`",
        ),
        (
            "`lib.rs::Type::method ~15`",
            "`two/lib.rs::Type::method ~15`",
        ),
        (
            "`lib.rs::Type::method` (~15)",
            "`two/lib.rs::Type::method` (~15)",
        ),
        (
            "`lib.rs::Type::method` (~90-95)",
            "`two/lib.rs::Type::method` (~11-16)",
        ),
        (
            "é `` lib.rs::Type::method `` tail\r\n",
            "é `` two/lib.rs::Type::method `` tail\r\n",
        ),
        (
            "x\né ``lib.rs::Type::method()`` (~99-100)\n",
            "x\né ``two/lib.rs::Type::method()`` (~11-16)\n",
        ),
    ] {
        let (updated, fixes) = complete(source, clean, false);
        assert_eq!(updated, expected, "{source}");
        assert_eq!(fixes.len(), 1, "{source}");
        let fix = &fixes[0];
        let span = |text: &str| {
            let anchor = extract(text).remove(0);
            anchor.text
        };
        assert_eq!(fix.line, source.lines().count(), "{source}");
        assert_eq!(fix.before, span(source));
        assert_eq!(fix.after, span(expected));
        let (again, fixes) = complete(expected, clean, false);
        assert_eq!(again, expected);
        assert!(fixes.is_empty(), "{expected}");
    }
}

#[test]
fn fix_completes_unique_short_paths_without_a_saved_outline() {
    for (source, expected, file, nodes, dirty) in [
        (
            "`lib.rs::Type::method`",
            "`src/lib.rs::Type::method`",
            "src/lib.rs",
            None,
            true,
        ),
        ("`lib.rs:~10`", "`src/lib.rs:~10`", "src/lib.rs", None, true),
        (
            "`design.md:~1`",
            "`docs/design.md:~1`",
            "docs/design.md",
            None,
            false,
        ),
        (
            "`lib.rs::Type::method ~90`",
            "`src/lib.rs::Type::method ~11`",
            "src/lib.rs",
            Some(fixed_symbols()),
            false,
        ),
        (
            "`lib.rs::Type::method`",
            "`src/lib.rs::Type::method`",
            "src/lib.rs",
            Some(fixed_symbols()),
            false,
        ),
        (
            "`lib.rs::Type::method ~90`",
            "`src/lib.rs::Type::method ~90`",
            "src/lib.rs",
            Some(fixed_symbols()),
            true,
        ),
    ] {
        let files = vec![(file, nodes, dirty)];
        let (updated, fixes) = rewrite_in(source, files.clone());
        assert_eq!(updated, expected, "{source}");
        assert_eq!(fixes.len(), 1, "{source}");
        assert_eq!(fixes[0].before, extract(source)[0].text);
        assert_eq!(fixes[0].after, extract(expected)[0].text);
        let (again, fixes) = rewrite_in(expected, files);
        assert_eq!(again, expected);
        assert!(fixes.is_empty(), "{expected}");
    }
    for (source, file) in [
        ("`lib.rs::Type::method\n`", "src/lib.rs"),
        ("`design.md:~1`", "docs/my notes/design.md"),
        ("`colon.txt:1`", "a:b/colon.txt"),
    ] {
        let (updated, fixes) = rewrite_in(source, vec![(file, None, true)]);
        assert_eq!(updated, source);
        assert!(fixes.is_empty(), "{source}");
    }
}

#[test]
fn fix_leaves_a_short_path_no_one_file_settles() {
    let clean = [false; 3];
    for (source, dirty, twice) in [
        ("`lib.rs::Type::method`", clean, true),
        ("`lib.rs::Type::method ~11`", clean, true),
        ("`lib.rs::absent`", clean, false),
        ("`lib.rs:~10`", clean, false),
        ("`lib.rs::Type::method`", [false, true, false], false),
        ("`lib.rs::Type::method`", [true, false, false], false),
        ("`o/r@v1:lib.rs::Type::method`", clean, false),
        ("`lib.rs::Type::method\n`", clean, false),
    ] {
        let (updated, fixes) = complete(source, dirty, twice);
        assert_eq!(updated, source);
        assert!(fixes.is_empty(), "{source}");
    }
}

#[test]
fn fix_stops_outlining_short_path_candidates_at_the_second_definer() {
    let source = "`lib.rs::Type::method`";
    let (updated, fixes) = rewrite_in(
        source,
        vec![
            ("one/lib.rs", Some(fixed_symbols()), false),
            ("two/lib.rs", Some(fixed_symbols()), false),
            ("three/lib.rs", None, false),
        ],
    );
    assert_eq!(updated, source);
    assert!(fixes.is_empty());
}

#[test]
fn fix_preserves_hint_forms_and_every_other_byte() {
    for old in [1, 12] {
        for (before, after) in [
            (format!("~{old}"), "~11"),
            (format!(":{old}"), ":11"),
            (format!("({old})"), "(11)"),
            (format!("~{old}-{}", old + 1), "~11-16"),
            (format!("({old}-{})", old + 1), "(11-16)"),
            (format!(":{old}:99"), ":12:5"),
            (format!("({old}:99)"), "(12:5)"),
        ] {
            for (source, expected) in [
                (
                    format!("é `a.rs::Type::method {before}` tail\r\n"),
                    format!("é `a.rs::Type::method {after}` tail\r\n"),
                ),
                (
                    format!("é `a.rs::Type::method` {before} tail\n"),
                    format!("é `a.rs::Type::method` {after} tail\n"),
                ),
                (
                    format!("é `` a.rs::Type::method {before} `` tail\n"),
                    format!("é `` a.rs::Type::method {after} `` tail\n"),
                ),
            ] {
                assert_eq!(rewrite_hints(&source, false), expected, "{source}");
                assert_eq!(rewrite_hints(&expected, false), expected);
            }
        }
    }
}

#[test]
fn fix_refreshes_trailing_hints_across_markdown_contexts() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (source, refreshed) in [
        (
            "é `a.rs::Type::method` (200-210) tail\r\n",
            "é `a.rs::Type::method` (11-16) tail\r\n",
        ),
        (
            "é `` a.rs::Type `` (200-210) tail\n",
            "é `` a.rs::Type `` (1-3) tail\n",
        ),
        (
            "`a.rs::Type` (200-210) (see below)",
            "`a.rs::Type` (1-3) (see below)",
        ),
        ("`a.rs::Type` (200-210), then", "`a.rs::Type` (1-3), then"),
        ("`a.rs::Type` (200-210)(see)", "`a.rs::Type` (1-3)(see)"),
        ("`a.rs::Type`(200-210)(see)", "`a.rs::Type`(1-3)(see)"),
        (
            "end `a.rs::Type` (200-210)\nnext",
            "end `a.rs::Type` (1-3)\nnext",
        ),
        ("*`a.rs::Type` (200-210)*", "*`a.rs::Type` (1-3)*"),
        (
            "**bold `a.rs::Type` (200-210)**",
            "**bold `a.rs::Type` (1-3)**",
        ),
        (
            "[`a.rs::Type` (200-210)](x.md)",
            "[`a.rs::Type` (1-3)](x.md)",
        ),
        (
            "| a | `a.rs::Type` (200-210) |\n|---|---|\n",
            "| a | `a.rs::Type` (1-3) |\n|---|---|\n",
        ),
    ] {
        let (updated, fixes) = rewrite_with(source, false);
        let (again, repeated) = rewrite_with(&updated, false);
        let anchors = extract(&updated);
        actual.push((
            updated,
            fixes.len(),
            again,
            repeated.len(),
            anchors[0].hint.is_some() && anchors[0].hint_source.is_some(),
        ));
        expected.push((refreshed.to_owned(), 1, refreshed.to_owned(), 0, true));
    }
    assert_eq!(actual, expected);
}

#[test]
fn open_ended_range_hints_are_reported_and_replaced_in_place() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for old in [1, 15] {
        for (before, after) in [
            (format!("({old}-)"), "(11-16)"),
            (format!("(~{old}-)"), "(~11-16)"),
        ] {
            for (source, refreshed) in [
                (
                    format!("é `a.rs::Type::method {before}` tail\r\n"),
                    format!("é `a.rs::Type::method {after}` tail\r\n"),
                ),
                (
                    format!("é `a.rs::Type::method` {before} tail\n"),
                    format!("é `a.rs::Type::method` {after} tail\n"),
                ),
                (
                    format!("é `` a.rs::Type::method {before} `` tail\n"),
                    format!("é `` a.rs::Type::method {after} `` tail\n"),
                ),
                (
                    format!("é `a.rs::Type::method(){before}` tail\n"),
                    format!("é `a.rs::Type::method(){after}` tail\n"),
                ),
            ] {
                let checked =
                    check_symbol(extract(&source).remove(0), "a.rs".into(), &fixed_symbols());
                let (updated, fixes) = rewrite_with(&source, false);
                let (again, repeated) = rewrite_with(&updated, false);
                actual.push((checked.status, updated, fixes.len(), again, repeated.len()));
                expected.push((
                    Status::LineOutside,
                    refreshed.clone(),
                    1,
                    refreshed.clone(),
                    0,
                ));
            }
        }
    }
    let malformed = ["(-)", "(12-", "(12--14)"]
        .into_iter()
        .flat_map(|hint| {
            [
                format!("`a.rs::Type::method {hint}`"),
                format!("`a.rs::Type::method` {hint}"),
            ]
        })
        .map(|source| {
            (
                extract(&source)[0].hint.is_none(),
                rewrite_hints(&source, false) == source,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!((actual, malformed), (expected, vec![(true, true); 6]));
}

#[test]
fn fix_keeps_inside_hints_and_refreshes_other_forms() {
    for (name, before, after, inside) in [
        ("Type::method", "~15", "~15", true),
        ("Type::method", "~16", "~16", true),
        ("Type::method", ":15", ":15", true),
        ("Type::method", ":~15", ":~15", true),
        ("Type::method", "(15)", "(15)", true),
        ("Type::method", "(~15)", "(~15)", true),
        ("Type::method", "~11", "~11", false),
        ("Type::method", "~14", "~11", false),
        ("Type::method", "~17", "~11", false),
        ("Type::method", "(~19)", "(~11)", false),
        ("Type::method", "~15-16", "~11-16", false),
        ("Type::method", "(~15-15)", "(~11-16)", false),
        ("Type::method", ":15:3", ":12:5", false),
        ("Type::method", "(15:3)", "(12:5)", false),
        ("Type::field", "~5", "~2", false),
        ("Type", "~20", "~20", true),
    ] {
        for source in [
            format!("é `a.rs::{name} {before}` tail\r\n"),
            format!("é `a.rs::{name}` {before} tail\n"),
            format!("é `` a.rs::{name} {before} `` tail\n"),
        ] {
            let (updated, fixes) = rewrite_with(&source, false);
            assert_eq!(updated, source.replace(before, after), "{source}");
            assert_eq!(fixes.is_empty(), before == after, "{source}");
            let checked =
                check_symbol(extract(&updated).remove(0), "a.rs".into(), &fixed_symbols());
            assert_eq!(
                serde_json::to_value(checked.status).unwrap(),
                if inside { "line-inside" } else { "ok" },
                "{source}"
            );
            assert_eq!(rewrite_hints(&updated, false), updated);
            assert_eq!(rewrite_hints(&source, true), source);
        }
    }
    let mut nodes = fixed_symbols();
    nodes.push(nodes[3].clone());
    let source = "`a.rs::Type::method ~15`";
    let (updated, fixes) = rewrite_in(source, vec![("a.rs", Some(nodes.clone()), false)]);
    assert_eq!(updated, source);
    assert!(fixes.is_empty());
    assert_eq!(
        check_symbol(anchor("a.rs::Type::method ~15"), "a.rs".into(), &nodes).status,
        Status::Ok
    );
}

#[test]
fn fix_skips_dirty_ambiguous_and_unmappable_anchors() {
    let source = "`a.rs::Type::method ~90`";
    assert_eq!(rewrite_hints(source, true), source);
    let source = "`a.rs::duplicate ~200` `a.rs::absent ~99` `a.rs::Type::method` `a.rs::Type` `a.rs:99` `o/r@v1:a.rs::Type::method ~99` `a.rs::Type::method\n~99`";
    assert_eq!(rewrite_hints(source, false), source);
    assert_eq!(
        rewrite_hints("``a.rs::Type::method()`` (~99-100)", false),
        "``a.rs::Type::method()`` (~11-16)"
    );
}

#[test]
fn fix_uses_the_single_hit_selected_by_a_hint() {
    for (source, expected) in [
        ("`a.rs::Type ~4-5`", "`a.rs::Type ~1-3`"),
        ("`a.rs::load ~93`", "`a.rs::load ~91`"),
        ("`a.rs::load ~98`", "`a.rs::load ~91`"),
        ("`a.rs::load ~200`", "`a.rs::load ~91`"),
        ("`a.rs::Type (200-210)`", "`a.rs::Type (1-3)`"),
        ("`a.rs::Type ~12`", "`a.rs::Type ~10`"),
    ] {
        assert_eq!(rewrite_hints(source, false), expected);
        assert_eq!(rewrite_hints(expected, false), expected);
        assert_eq!(rewrite_hints(source, true), source);
    }
}

fn node(
    name: &str,
    kind: u32,
    start: u32,
    end: u32,
    children: serde_json::Value,
) -> serde_json::Value {
    let range = json!({"start":{"line":start,"character":0},"end":{"line":end,"character":1}});
    json!({"name":name,"kind":kind,"range":range,"selectionRange":range,"children":children})
}

fn symbols() -> Vec<Candidate> {
    outline(json!([
        node("Type", 23, 0, 2, json!([node("field", 8, 1, 1, json!([]))])),
        node(
            "impl Type<'a>",
            19,
            9,
            30,
            json!([node("method", 6, 10, 15, json!([]))])
        ),
        node(
            "impl std::fmt::Trait for Type<T>",
            19,
            39,
            60,
            json!([node("second", 6, 40, 45, json!([]))])
        ),
        node(
            "tests",
            2,
            70,
            80,
            json!([node("helper", 12, 72, 75, json!([]))])
        ),
        node("load", 12, 90, 95, json!([])),
        node(
            "impl SeatLoader<'_>",
            19,
            99,
            120,
            json!([node("load", 6, 100, 105, json!([]))])
        ),
        node(
            "Foo",
            5,
            130,
            150,
            json!([
                node("bar", 6, 132, 140, json!([])),
                node("duplicate", 6, 142, 144, json!([]))
            ])
        ),
        node("field", 12, 160, 162, json!([])),
        node(
            "Other",
            5,
            170,
            180,
            json!([node("duplicate", 6, 172, 174, json!([]))])
        )
    ]))
    .unwrap()
}

#[test]
fn bare_ranges_after_symbol_anchors_remain_prose() {
    let anchors = extract("`a.rs::X` 2020-2024");
    assert_eq!(anchors.len(), 1);
    assert_eq!(anchors[0].hint, None);
    assert_eq!(anchors[0].text, "a.rs::X");
}

#[test]
fn prose_quantities_after_anchors_are_not_hints_or_rewritten() {
    for source in [
        "`a.rs::Type::method` ~10ms",
        "`a.rs::Type::method` ~50%",
        "`a.rs::Type::method` ~1.5s",
        "`a.rs::Type::method` ~1.5",
        "`a.rs::Type::method` ~10-20ms",
        "`a.rs::Type::method` ~10_000",
        "`a.rs::Type::method` ~10,000 rows",
        "`a.rs::Type::method` ~10..20",
        "`a.rs::Type::method` ~10..=20",
        "`a.rs::Type::method` ~10/s",
        "`a.rs::Type::method ~10ms`",
        "`a.rs::Type::method :10ms`",
    ] {
        let anchors = extract(source);
        assert_eq!(anchors.len(), 1, "{source}");
        assert_eq!(anchors[0].hint, None, "{source}");
        let (updated, fixes) = rewrite_with(source, false);
        assert_eq!(updated, source, "{source}");
        assert!(fixes.is_empty(), "{source}");
    }
    for (source, expected) in [
        (
            "`a.rs::Type::method` ~90, then",
            "`a.rs::Type::method` ~11, then",
        ),
        ("`a.rs::Type::method` ~90.", "`a.rs::Type::method` ~11."),
        ("`a.rs::Type::method` ~90...", "`a.rs::Type::method` ~11..."),
        (
            "(see `a.rs::Type::method` ~90)",
            "(see `a.rs::Type::method` ~11)",
        ),
    ] {
        let (updated, fixes) = rewrite_with(source, false);
        assert_eq!(updated, expected, "{source}");
        assert_eq!(fixes.len(), 1, "{source}");
    }
}

#[test]
fn pasted_definition_span_is_a_line_anchor() {
    let anchors = extract("`src/lib.rs:124:12 (120-184)`");
    assert_eq!(anchors.len(), 1, "pasted definition must be recognized");
    let parsed = &anchors[0];
    assert_eq!(parsed.symbol, None);
    assert_eq!(parsed.hint.map(|hint| hint.lines), Some([120, 184]));
    assert_eq!(
        anchor("src/lib.rs:124:12").hint.map(|hint| hint.lines),
        Some([124, 124])
    );
}

#[test]
fn sample_anchors_match_the_hand_read_grammar() {
    let text = include_str!("../../../tests/fixtures/lsp-check/explore-sample.md");
    let expected = [
        (
            7,
            "crates/rimz/src/cli/room/start_notice.rs",
            "report_start_notices",
            None,
        ),
        (7, "cli/room/mod.rs", "run", None),
        (8, "start_notice.rs", "broken_config_notice_for", None),
        (8, "config.rs", "ConfigErr", None),
        (
            9,
            "crates/rimz/src/cli/render/mod.rs",
            "definition_notice",
            None,
        ),
        (9, "start_notice.rs", "broken_config_notice_for", None),
        (9, "cli/doctor/render.rs", "render_machine_config", None),
        (
            10,
            "crates/rimz/src/config.rs",
            "broken_machine_files",
            None,
        ),
        (10, "start_notice.rs", "report_start_notices", None),
        (10, "cli/doctor.rs", "collect_machine_config", None),
        (11, "config.rs", "ConfigErr::validation_message", None),
        (12, "config.rs", "ConfigNotices::definition_errors", None),
        (12, "config.rs", "DefinitionError", None),
        (12, "config/definitions/mod.rs", "DefinitionErr", None),
        (12, "harness/plan/tests.rs", "", Some([407, 407])),
        (12, "cli/agents_cmd/tests.rs", "", Some([2495, 2495])),
        (
            13,
            "crates/rimz/src/config/definitions/mod.rs",
            "DefinitionErr",
            None,
        ),
        (14, "definitions/mod.rs", "LoadedDefinitions::failed", None),
        (
            16,
            "definitions/agent.rs",
            "Resolver::resolve_one",
            Some([169, 169]),
        ),
        (
            18,
            "definitions/team.rs",
            "SeatLoader::load",
            Some([276, 276]),
        ),
        (18, "definitions/tests.rs", "", Some([581, 581])),
        (19, "definitions/agent.rs", "skills", Some([467, 467])),
        (19, "config/skills.rs", "SkillName", None),
        (
            20,
            "crates/rimz/src/cli/doctor.rs",
            "collect_machine_config",
            None,
        ),
        (20, "doctor/render.rs", "render_machine_config", None),
        (
            20,
            "doctor/render/tests.rs",
            "machine_config_definition_problem_names_launch_precondition",
            None,
        ),
        (20, "doctor/render.rs", "detail", None),
        (
            21,
            "crates/rimz/src/cli/agents_cmd/validate.rs",
            "run",
            None,
        ),
        (21, "validate.rs", "load", None),
        (
            22,
            "crates/rimz/src/cli/mod.rs",
            "report_definition_errors",
            None,
        ),
        (23, "cli/render/mod.rs", "home_relative", None),
        (24, "docs/guide/configuration.md", "", Some([96, 96])),
        (36, "cli/room/mod.rs", "run", None),
    ];
    let anchors = extract(text);
    let actual: Vec<_> = anchors
        .iter()
        .map(|a| {
            (
                a.line,
                a.path.as_str(),
                a.symbol.as_ref().map(|s| s.join("::")).unwrap_or_default(),
                a.hint.map(|hint| hint.lines),
            )
        })
        .collect();
    let expected: Vec<_> = expected
        .into_iter()
        .map(|(l, p, s, h)| (l, p, s.to_owned(), h))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn extractor_handles_decorations_hints_and_excludes_nonanchors() {
    let text = "`config.rs::ConfigErr::Definition(DefinitionErr)`\n`a.rs::Type<T>::method()` (~12-14)\n`a.rs::Type.field: Value`\n`a.rs::f:9:2`\n`a.rs:~7-8`\n`a.rs::` `Type::method` `config::Error` `a.rs` `cargo test 'a.rs::f'` `127.0.0.1:8080` `v1.2:3` `..Default::default()` `Foo{..Default::default()}` `a..b::c` `..Default:~3` `...rest::x`\n```rust\n`a.rs::fake`\n```\n";
    let anchors = extract(text);
    assert_eq!(anchors.len(), 5);
    assert_eq!(
        anchors[0].symbol.as_ref().unwrap(),
        &["ConfigErr", "Definition"]
    );
    assert_eq!(anchors[1].symbol.as_ref().unwrap(), &["Type", "method"]);
    assert_eq!(anchors[1].hint.map(|hint| hint.lines), Some([12, 14]));
    assert!(anchors[1].text.ends_with("(~12-14)"));
    assert_eq!(anchors[2].symbol.as_ref().unwrap(), &["Type", "field"]);
    assert_eq!(anchors[3].hint.map(|hint| hint.lines), Some([9, 9]));
    assert_eq!(anchors[4].hint.map(|hint| hint.lines), Some([7, 8]));
    for hint in [
        "(~12)", "(12)", "(~12-14)", "(12-14)", "~12", ":~12", ":12", ":12:3",
    ] {
        assert_eq!(
            extract(&format!("`a.rs::f` {hint}"))[0].hint.unwrap().lines[0],
            12
        );
        assert_eq!(
            anchor(&format!("a.rs::f {hint}")).hint.unwrap().lines[0],
            12
        );
    }
    assert_eq!(anchor("../src/a.rs::f").path, "../src/a.rs");
    assert_eq!(anchor(".../x.rs::f").path, ".../x.rs");
    assert!(extract("```md\n`a.rs::f`\n```").is_empty());
    assert!(
        !extract(include_str!(
            "../../../tests/fixtures/lsp-check/plan-sample.md"
        ))
        .is_empty()
    );
}

#[test]
fn generic_function_pointer_arrow_does_not_end_symbol_anchor() {
    let anchors = extract(
        "`a.rs::Wrap<fn(u8) -> u8>::call`\n`a.rs::Wrap<fn(u8) -> u8>::call ~11`\n`a.rs::Wrap<fn(A) -> Result<B, C>>::call`\n",
    );
    assert_eq!(anchors.len(), 3);
    assert_eq!(
        anchors[0].symbol.as_deref(),
        Some(["Wrap".to_owned(), "call".to_owned()].as_slice())
    );
    assert_eq!(
        anchors[1].symbol.as_deref(),
        Some(["Wrap".to_owned(), "call".to_owned()].as_slice())
    );
    assert_eq!(anchors[1].hint.map(|hint| hint.lines), Some([11, 11]));
    assert_eq!(
        anchors[2].symbol.as_deref(),
        Some(["Wrap".to_owned(), "call".to_owned()].as_slice())
    );
}

#[test]
fn repo_qualifiers_wrap_local_anchor_grammar() {
    for (text, qualifier, path, symbol, hint) in [
        (
            "ghostty-org/ghostty@v1.3.1:src/terminal/kitty/graphics_storage.zig::ImageStorage.delete",
            "ghostty-org/ghostty@v1.3.1",
            "src/terminal/kitty/graphics_storage.zig",
            Some(vec!["ImageStorage", "delete"]),
            None,
        ),
        (
            "kovidgoyal/kitty@c73326a:kitty/graphics.c:~120",
            "kovidgoyal/kitty@c73326a",
            "kitty/graphics.c",
            None,
            Some([120, 120]),
        ),
        (
            "kovidgoyal/kitty@c73326a:kitty/graphics.c::filter_refs",
            "kovidgoyal/kitty@c73326a",
            "kitty/graphics.c",
            Some(vec!["filter_refs"]),
            None,
        ),
        (
            "o/r@release/1.2:a.rs:~3",
            "o/r@release/1.2",
            "a.rs",
            None,
            Some([3, 3]),
        ),
        (
            "o/r@v1:a.rs::Type<T>::f() (~12)",
            "o/r@v1",
            "a.rs",
            Some(vec!["Type", "f"]),
            Some([12, 12]),
        ),
    ] {
        let extracted = extract(&format!("`{text}`"));
        assert_eq!(extracted.len(), 1, "{text}");
        let actual = &extracted[0];
        assert_eq!(actual.qualifier.as_deref(), Some(qualifier));
        assert_eq!(actual.path, path);
        assert_eq!(
            actual.symbol,
            symbol.map(|s| s.into_iter().map(str::to_owned).collect())
        );
        assert_eq!(actual.hint.map(|hint| hint.lines), hint);
        assert_eq!(actual.text, text);
    }
    let trailing = extract("`o/r@v1:a.zig::f` (~12)");
    assert_eq!(trailing.len(), 1);
    assert_eq!(trailing[0].hint.map(|hint| hint.lines), Some([12, 12]));
    assert_eq!(trailing[0].text, "o/r@v1:a.zig::f (~12)");
    for text in [
        "o/r@v1",
        "o/r@v1:",
        "o/r@:a.rs::f",
        "a/b/c@v1:a.rs::f",
        "o/r@v1:notapath",
        "o/r@v 1:a.rs::f",
        "o!/r@v1:a.rs::f",
    ] {
        assert!(extract(&format!("`{text}`")).is_empty(), "{text}");
    }
    assert_eq!(anchor("node_modules/@types/x.ts::T").qualifier, None);
}

#[test]
fn external_only_report_needs_no_server_or_checkout_path() {
    let root = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root.path())
            .status()
            .unwrap()
            .success()
    );
    let notes = root.path().join("notes.md");
    let text = "o/r@v1:absent.rs::f (~12)";
    std::fs::write(&notes, format!("`{text}`")).unwrap();
    let query = test_query_context(root.path(), vec![], BTreeMap::new(), None, None);
    let report = run(&query, &[notes], false).unwrap().remove(0).unwrap();
    assert_eq!(report.exit_code(), 0);
    let rendered = report.render(false).unwrap();
    assert_eq!(rendered.lines().count(), 1);
    assert!(rendered.ends_with("0 ok, 0 failed, 0 unchecked, 1 external\n"));
    let value: serde_json::Value = serde_json::from_str(&report.render(true).unwrap()).unwrap();
    assert_eq!(
        value["summary"],
        json!({"anchors":1,"ok":0,"failed":0,"unchecked":0,"external":1})
    );
    assert_eq!(
        value["anchors"][0],
        json!({"line":1,"text":text,"status":"external","path":null,"symbol":["f"],"hint":[12,12],"range":null,"candidates":[],"files":[],"detail":"o/r@v1"})
    );
}

#[test]
fn exact_ignored_paths_resolve_without_joining_suffix_matches() {
    let root = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root.path())
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(root.path().join(".gitignore"), "plan-notes.md\nnotes.md\n").unwrap();
    std::fs::create_dir(root.path().join("sub")).unwrap();
    for file in ["plan-notes.md", "tracked.md", "sub/notes.md"] {
        std::fs::write(root.path().join(file), "one\ntwo\nthree\n").unwrap();
    }
    assert!(
        std::process::Command::new("git")
            .args(["add", "tracked.md"])
            .current_dir(root.path())
            .status()
            .unwrap()
            .success()
    );
    let notes = root.path().join("anchors.md");
    std::fs::write(
        &notes,
        "`plan-notes.md:~2`\n`tracked.md:~2`\n`plan-notes.md:~99`\n`absent.md:~1`\n`notes.md:~1`\n",
    )
    .unwrap();
    let query = test_query_context(root.path(), vec![], BTreeMap::new(), None, None);
    let report = run(&query, &[notes], false).unwrap().remove(0).unwrap();
    assert_eq!(
        report
            .anchors
            .iter()
            .map(|anchor| anchor.status)
            .collect::<Vec<_>>(),
        [
            Status::Ok,
            Status::Ok,
            Status::LineOutside,
            Status::MissingPath,
            Status::MissingPath,
        ]
    );
    assert_eq!(report.anchors[0].path, Some("plan-notes.md".into()));
    assert_eq!(report.anchors[1].path, Some("tracked.md".into()));
    assert_eq!(report.anchors[2].detail, "file has 3 lines");
    for anchor in &report.anchors[3..] {
        assert_eq!(anchor.detail, "no matching checkout file");
    }
    assert_eq!(report.exit_code(), 7);
    assert_eq!(report.summary.anchors, 5);
    assert_eq!(report.summary.ok, 2);
    assert_eq!(report.summary.failed, 3);
}

#[test]
fn hint_markers_distinguish_locations_from_ordinary_numbers() {
    for text in ["`a.rs::f` 12 callers", "`a.rs::f 12 callers`"] {
        let anchors = extract(text);
        assert_eq!(anchors.len(), 1);
        assert_eq!(anchors[0].hint, None);
    }
    for text in ["`a.rs:(12)`", "`a.rs:12items`", "`a.rs: 12`"] {
        assert!(extract(text).is_empty(), "{text}");
    }
}

#[test]
fn numeric_symbol_segments_stay_distinct_from_line_hints() {
    for name in ["Tuple::0", "Tuple.0"] {
        let extracted = anchor(&format!("a.rs::{name}"));
        assert_eq!(extracted.symbol.unwrap(), ["Tuple", "0"]);
        assert_eq!(extracted.hint, None);
    }
    assert_eq!(
        anchor("a.rs::Tuple::0:12").hint.map(|hint| hint.lines),
        Some([12, 12])
    );
}

#[test]
fn paths_use_exact_then_component_suffix_and_reject_outside_root() {
    let files = [
        "src/a.rs",
        "one/definitions/mod.rs",
        "two/mod.rs",
        "config.rs",
        "other/config.rs",
    ]
    .map(PathBuf::from);
    let root = Path::new("/abs/root");
    for p in ["src/a.rs", "./src/a.rs", "/abs/root/src/a.rs"] {
        assert_eq!(
            resolve(root, &files, p),
            PathMatch::Exact(PathBuf::from("src/a.rs"))
        );
    }
    assert_eq!(
        resolve(root, &files, "config.rs"),
        PathMatch::Exact(PathBuf::from("config.rs"))
    );
    assert_eq!(
        resolve(root, &[PathBuf::from("other/config.rs")], "config.rs"),
        PathMatch::Suffix(vec![PathBuf::from("other/config.rs")])
    );
    assert_eq!(
        resolve(root, &files, "definitions/mod.rs"),
        PathMatch::Suffix(vec![PathBuf::from("one/definitions/mod.rs")])
    );
    assert_eq!(
        resolve(root, &files, "mod.rs"),
        PathMatch::Suffix(vec!["one/definitions/mod.rs".into(), "two/mod.rs".into()])
    );
    for p in ["onfig.rs", "/outside/src/a.rs", "../src/a.rs"] {
        assert_eq!(resolve(root, &files, p), PathMatch::Suffix(Vec::new()));
    }
}

#[test]
fn outlines_match_language_neutral_ancestor_subsequences() {
    let nodes = symbols();
    for name in [
        "Type::method",
        "method",
        "Type::second",
        "tests::helper",
        "helper",
        "SeatLoader::load",
        "field",
        "Type.field",
        "Type::field",
        "Foo.bar",
        "Foo::bar",
    ] {
        assert_eq!(
            check_symbol(anchor(&format!("a.rs::{name}")), "a.rs".into(), &nodes).status,
            Status::Ok,
            "{name}"
        );
    }
    for (line, status) in [
        (93, Status::Ok),
        (103, Status::LineOutside),
        (200, Status::LineOutside),
    ] {
        assert_eq!(
            check_symbol(
                anchor(&format!("a.rs::load (~{line})")),
                "a.rs".into(),
                &nodes
            )
            .status,
            status
        );
    }
    for (name, names) in [
        ("load", vec!["load"]),
        ("field", vec!["field"]),
        ("Type::field", vec!["Type::field"]),
        (
            "Type",
            vec!["Type", "impl Type<'a>", "impl std::fmt::Trait for Type<T>"],
        ),
    ] {
        let chain = anchor(&format!("a.rs::{name}")).symbol.unwrap();
        assert_eq!(
            symbol_hits(&nodes, &chain)
                .iter()
                .map(|node| node.name.as_str())
                .collect::<Vec<_>>(),
            names
        );
    }
    let outside = check_symbol(anchor("a.rs::load ~200"), "a.rs".into(), &nodes);
    assert_eq!(outside.detail, "function load is at 91-96");
    assert_eq!(
        check_symbol(anchor("a.rs::fmt::second"), "a.rs".into(), &nodes).status,
        Status::MissingSymbol
    );
    let missing = check_symbol(anchor("a.rs::Absent::load"), "a.rs".into(), &nodes);
    assert_eq!(missing.status, Status::MissingSymbol);
    assert_eq!(missing.candidates.len(), 2);
    assert_eq!(missing.candidates[1].name, "impl SeatLoader<'_>::load");
    let flat = outline(json!([{"name":"method","kind":6,"containerName":"outer.Type","location":{"uri":"file:///a.rs","range":{"start":{"line":3,"character":0},"end":{"line":4,"character":1}}}}])).unwrap();
    assert_eq!(
        check_symbol(anchor("a.rs::Type::method"), "a.rs".into(), &flat).status,
        Status::Ok
    );
    let child_impl = outline(json!([node(
        "impl super::Backend",
        19,
        0,
        9,
        json!([node("probe", 6, 2, 8, json!([]))])
    )]))
    .unwrap();
    assert_eq!(
        check_symbol(anchor("a.rs::Backend::probe"), "a.rs".into(), &child_impl).status,
        Status::Ok
    );
    let module = outline(json!([node("tests", 2, 0, 0, json!([]))])).unwrap();
    let missing = check_symbol(anchor("a.rs::tests::helper"), "a.rs".into(), &module);
    assert_eq!(missing.status, Status::MissingSymbol);
    assert_eq!(missing.candidates[0].name, "tests");
    assert_eq!(missing.candidates[0].kind, "module");
}

#[test]
fn hints_accept_three_lines_of_slack_and_report_actual_ranges() {
    let nodes = symbols();
    for (line, status) in [
        (7, Status::LineOutside),
        (8, Status::Ok),
        (19, Status::Ok),
        (20, Status::LineOutside),
    ] {
        let verdict = check_symbol(
            anchor(&format!("a.rs::Type::method (~{line})")),
            "a.rs".into(),
            &nodes,
        );
        assert_eq!(verdict.status, status);
        if status == Status::LineOutside {
            assert_eq!(verdict.candidates[0].range, [11, 16]);
        }
    }
    assert_eq!(
        check_lines(anchor("a.rs:12"), "a.rs".into(), 12).status,
        Status::Ok
    );
    let outside = check_lines(anchor("a.rs:13"), "a.rs".into(), 12);
    assert_eq!(outside.status, Status::LineOutside);
    assert!(outside.detail.contains("12 lines"));
    assert_eq!(
        check_lines(anchor("a.rs:0"), "a.rs".into(), 12).status,
        Status::LineOutside
    );
    assert_eq!(
        check_lines(anchor("a.rs:12-11"), "a.rs".into(), 12).status,
        Status::LineOutside
    );
}

#[test]
fn single_number_hints_inside_items_are_flagged() {
    let nodes = symbols();
    for (name, hint, line, range, kind, item) in [
        (
            "Type::method",
            "(~15)",
            15,
            [11, 16],
            "method",
            "impl Type<'a>::method",
        ),
        (
            "Type::method",
            "~16",
            16,
            [11, 16],
            "method",
            "impl Type<'a>::method",
        ),
        (
            "Type::method",
            ":15",
            15,
            [11, 16],
            "method",
            "impl Type<'a>::method",
        ),
        (
            "Type::method",
            "(15)",
            15,
            [11, 16],
            "method",
            "impl Type<'a>::method",
        ),
        (
            "Type::method",
            ":~15",
            15,
            [11, 16],
            "method",
            "impl Type<'a>::method",
        ),
        ("Type", "~20", 20, [10, 31], "object", "impl Type<'a>"),
    ] {
        for source in [
            format!("`a.rs::{name} {hint}`"),
            format!("`a.rs::{name}` {hint}"),
        ] {
            let checked = check_symbol(extract(&source).remove(0), "a.rs".into(), &nodes);
            assert_eq!(
                serde_json::to_value(checked.status).unwrap(),
                "line-inside",
                "{source}"
            );
            assert_eq!(checked.range, Some(range));
            assert_eq!(checked.hint, Some([line, line]));
            assert!(checked.candidates.is_empty());
            assert_eq!(
                checked.detail,
                format!(
                    "line {line} is inside {kind} {item} at {}-{}; cite it as a.rs:~{line}",
                    range[0], range[1]
                )
            );
        }
    }
    for hint in [
        "~11", "~14", "~17", "(~19)", "~15-16", "(~15-15)", ":15:3", "(15:3)",
    ] {
        assert_eq!(
            check_symbol(
                anchor(&format!("a.rs::Type::method {hint}")),
                "a.rs".into(),
                &nodes
            )
            .status,
            Status::Ok,
            "{hint}"
        );
    }
}

#[test]
fn reports_render_inside_hints_as_failures() {
    let checked = check_symbol(anchor("a.rs::Type::method ~15"), "a.rs".into(), &symbols());
    let report = Report::new(Path::new("notes.md"), Path::new("/root"), vec![checked]);
    assert_eq!(report.exit_code(), 7);
    assert_eq!(report.summary.failed, 1);
    assert_eq!(
        report.render(false).unwrap(),
        "notes.md:1  line-inside  a.rs::Type::method ~15  line 15 is inside method impl Type<'a>::method at 11-16; cite it as a.rs:~15\n1 anchors in notes.md: 0 ok, 1 failed, 0 unchecked, 0 external\n"
    );
    let value: serde_json::Value = serde_json::from_str(&report.render(true).unwrap()).unwrap();
    assert_eq!(value["anchors"][0]["status"], "line-inside");
    assert_eq!(
        value["summary"],
        json!({"anchors":1,"ok":0,"failed":1,"unchecked":0,"external":0})
    );
}

#[test]
fn reports_include_all_json_keys_but_only_non_ok_text_lines() {
    let mut unchecked = check_lines(anchor("a.py:1"), "a.py".into(), 1);
    unchecked.status = Status::Unchecked;
    let report = Report::new(
        Path::new("notes.md"),
        Path::new("/root"),
        vec![check_lines(anchor("a.rs:1"), "a.rs".into(), 1), unchecked],
    );
    assert_eq!(report.exit_code(), 0);
    assert_eq!(report.render(false).unwrap().lines().count(), 2);
    let mut anchors = report.anchors;
    anchors.push(check_lines(anchor("a.rs:2"), "a.rs".into(), 1));
    let mut short = verdict(anchor("b.rs:1"), Some("src/b.rs".into()), Status::ShortPath);
    short.detail = "resolves to src/b.rs".into();
    anchors.push(short);
    let mut report = Report::new(Path::new("notes.md"), Path::new("/root"), anchors);
    assert_eq!(report.exit_code(), 7);
    assert_eq!(report.summary.failed, 2);
    let text = report.render(false).unwrap();
    assert_eq!(text.lines().count(), 4);
    assert!(text.ends_with("4 anchors in notes.md: 1 ok, 2 failed, 1 unchecked, 0 external\n"));
    assert!(text.contains("notes.md:1  line-outside  a.rs:2  "));
    assert!(text.contains("notes.md:1  short-path  b.rs:1  resolves to src/b.rs\n"));
    let value: serde_json::Value = serde_json::from_str(&report.render(true).unwrap()).unwrap();
    let report_keys: Vec<_> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(report_keys, ["anchors", "checkout", "notes", "summary"]);
    assert_eq!(value["anchors"].as_array().unwrap().len(), 4);
    assert_eq!(value["anchors"][3]["status"], "short-path");
    assert_eq!(value["anchors"][3]["path"], "src/b.rs");
    assert_eq!(value["anchors"][3]["files"], json!([]));
    let keys: Vec<_> = value["anchors"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "candidates",
            "detail",
            "files",
            "hint",
            "line",
            "path",
            "range",
            "status",
            "symbol",
            "text"
        ]
    );
    assert_eq!(
        value["summary"],
        json!({"anchors":4,"ok":1,"failed":2,"unchecked":1,"external":0})
    );
    report.fixes = Some(Vec::new());
    let fixed_value: serde_json::Value =
        serde_json::from_str(&report.render(true).unwrap()).unwrap();
    let fixed_keys: Vec<_> = fixed_value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        fixed_keys,
        ["anchors", "checkout", "fixes", "notes", "summary"]
    );
    assert_eq!(fixed_value["fixes"], json!([]));
    assert_eq!(
        Report::new(Path::new("empty.md"), Path::new("/root"), vec![]).exit_code(),
        0
    );
}

#[test]
fn is_dirty_resolves_symlinks_and_ignores_dead_or_stopped_brokers() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let real = root.join("real.rs");
    let link = root.join("link.rs");
    std::fs::write(&real, "fn f() {}\n").unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let real_uri = url::Url::from_file_path(&real).unwrap().to_string();
    let live_pid = std::process::id();
    let live_token = crate::proc::process_start_token(live_pid).unwrap();
    let entry = |pid: u32, token: &str, state: serde_json::Value| -> registry::Entry {
        serde_json::from_value(json!({
            "root": root,
            "server": "rust",
            "nonce": "test",
            "broker_pid": pid,
            "broker_start_token": token,
            "state": state,
            "started_at_ms": 0,
            "estimate_bytes": 0,
            "settings_hash": "",
            "request_count": 0,
            "peak_rss_kb": 0,
            "leases": [],
            "attached": [{
                "pid": 0,
                "name": "test",
                "since_ms": 0,
                "open": [{"uri": real_uri, "owner": true, "dirty": true}]
            }]
        }))
        .unwrap()
    };

    let live_query = test_query_context(
        &root,
        vec![entry(live_pid, &live_token, json!("ready"))],
        BTreeMap::new(),
        None,
        None,
    );
    let live = Context::for_test(&live_query, Vec::new(), BTreeMap::new(), "show", None);
    assert!(live.is_dirty(Path::new("real.rs")).unwrap());
    assert!(
        live.is_dirty(Path::new("link.rs")).unwrap(),
        "symlink to dirty real file must read as dirty"
    );

    let dead_query = test_query_context(
        &root,
        vec![entry(live_pid, "stale-token", json!("ready"))],
        BTreeMap::new(),
        None,
        None,
    );
    let dead = Context::for_test(&dead_query, Vec::new(), BTreeMap::new(), "show", None);
    assert!(
        !dead.is_dirty(Path::new("real.rs")).unwrap(),
        "dead broker entry must not mark file dirty"
    );

    let stopped_query = test_query_context(
        &root,
        vec![entry(
            live_pid,
            &live_token,
            json!({"stopped": {"reason": "released", "at_ms": 0}}),
        )],
        BTreeMap::new(),
        None,
        None,
    );
    let stopped = Context::for_test(&stopped_query, Vec::new(), BTreeMap::new(), "show", None);
    assert!(
        !stopped.is_dirty(Path::new("real.rs")).unwrap(),
        "stopped broker entry must not mark file dirty"
    );
}

#[test]
fn unchecked_detail_handles_extensionless_and_dotted_paths() {
    assert_eq!(
        unchecked_detail(Path::new("Makefile")),
        "no navigating server configured for files without an extension"
    );
    assert_eq!(
        unchecked_detail(Path::new("dir/Dockerfile")),
        "no navigating server configured for files without an extension"
    );
    assert_eq!(
        unchecked_detail(Path::new("foo.")),
        "no navigating server configured for files without an extension"
    );
    assert_eq!(
        unchecked_detail(Path::new("a.py")),
        "no navigating server configured for .py"
    );
}
