use super::*;
use crate::lsp::history;
use serde_json::json;
use std::time::Instant;

fn server_config(value: serde_json::Value) -> LspServerConfig {
    serde_json::from_value(value).unwrap()
}

fn sample_entry(root: &str, project: Option<&str>, server: &str, settings_hash: &str) -> Entry {
    serde_json::from_value(json!({
        "root": root,
        "project": project,
        "server": server,
        "nonce": "n",
        "broker_pid": 1,
        "broker_start_token": "t",
        "server_pid": null,
        "server_start_token": null,
        "state": {"dormant": {"since_ms": 0, "reason": null}},
        "started_at_ms": 0,
        "ready_at_ms": null,
        "estimate_bytes": 0,
        "settings_hash": settings_hash,
        "request_count": 0,
        "last_request_at_ms": null,
        "peak_rss_kb": 0,
        "leases": []
    }))
    .unwrap()
}

#[test]
fn classify_checks_name_presence_settings_hash_and_untrusted_list() {
    let base = server_config(json!({
        "command": ["stub"],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"a": 1}
    }));
    let base_hash = history::settings_hash(&base);
    let edited_non_hash = server_config(json!({
        "command": ["stub"],
        "extensions": ["rs", "toml"],
        "root-markers": ["Cargo.toml", "Cargo.lock"],
        "kind": "rust-analyzer",
        "init-options": {"a": 1}
    }));
    let edited_command = server_config(json!({
        "command": ["stub", "--other"],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"a": 1}
    }));
    let edited_options = server_config(json!({
        "command": ["stub"],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"a": 2}
    }));
    let servers_with = |name: &str, cfg: LspServerConfig| BTreeMap::from([(name.to_owned(), cfg)]);
    let empty = BTreeMap::new();
    let entry = sample_entry("/checkout", Some("/repo"), "rust", &base_hash);
    let no_held = BTreeMap::new();
    let held = BTreeMap::from([(
        "rust".to_owned(),
        crate::trust::HeldItemRefusal::direct(
            crate::trust::ItemId::new(crate::trust::ItemKind::Lsp, "rust"),
            crate::trust::ItemState::New,
            None,
            None,
        ),
    )]);

    let actual = vec![
        (
            "present_hash_equal_trusted",
            classify(&entry, &servers_with("rust", base.clone()), &no_held),
        ),
        (
            "present_hash_equal_machine_namesake_in_untrusted",
            classify(&entry, &servers_with("rust", base), &held),
        ),
        (
            "non_hash_fields_edited_stays_current",
            classify(&entry, &servers_with("rust", edited_non_hash), &no_held),
        ),
        (
            "command_edited_trusted_is_stale",
            classify(
                &entry,
                &servers_with("rust", edited_command.clone()),
                &no_held,
            ),
        ),
        (
            "init_options_edited_trusted_is_stale",
            classify(&entry, &servers_with("rust", edited_options), &no_held),
        ),
        (
            "hash_differs_and_untrusted_project_override",
            classify(&entry, &servers_with("rust", edited_command), &held),
        ),
        (
            "absent_and_trusted_removed_is_stale",
            classify(&entry, &empty, &no_held),
        ),
        (
            "absent_and_untrusted_project_only",
            classify(&entry, &empty, &held),
        ),
    ];

    assert_eq!(
        actual,
        vec![
            ("present_hash_equal_trusted", Disposition::Current),
            (
                "present_hash_equal_machine_namesake_in_untrusted",
                Disposition::Current
            ),
            ("non_hash_fields_edited_stays_current", Disposition::Current),
            ("command_edited_trusted_is_stale", Disposition::Stale),
            ("init_options_edited_trusted_is_stale", Disposition::Stale),
            (
                "hash_differs_and_untrusted_project_override",
                Disposition::Untrusted
            ),
            ("absent_and_trusted_removed_is_stale", Disposition::Stale),
            ("absent_and_untrusted_project_only", Disposition::Untrusted),
        ]
    );
}

#[test]
fn scope_matches_checkout_server_and_project_including_legacy_none() {
    let main_row = sample_entry("/repo", Some("/repo"), "rust", "h");
    let sibling_server = sample_entry("/repo", Some("/repo"), "py", "h");
    let worktree_row = sample_entry("/repo-wt", Some("/repo"), "rust", "h");
    let legacy_row = sample_entry("/repo-wt", None, "legacy", "h");
    let other_repo = sample_entry("/other", Some("/other"), "rust", "h");

    let checkout_scope = Filter::from(Scope::Checkout {
        checkout: Path::new("/repo"),
        project: Path::new("/repo"),
    });
    let checkout_stale: Vec<_> = [&main_row, &sibling_server, &worktree_row, &other_repo]
        .into_iter()
        .map(|entry| checkout_scope.acts_on(entry, Disposition::Stale))
        .collect();
    let checkout_untrusted: Vec<_> = [&main_row, &sibling_server, &worktree_row, &other_repo]
        .into_iter()
        .map(|entry| checkout_scope.acts_on(entry, Disposition::Untrusted))
        .collect();

    let server_scope = Filter::from(Scope::Server {
        root: Path::new("/repo"),
        server: "rust",
    });
    let server_stale: Vec<_> = [&main_row, &sibling_server, &worktree_row]
        .into_iter()
        .map(|entry| server_scope.acts_on(entry, Disposition::Stale))
        .collect();
    let server_untrusted: Vec<_> = [&main_row, &sibling_server, &worktree_row]
        .into_iter()
        .map(|entry| server_scope.acts_on(entry, Disposition::Untrusted))
        .collect();

    let project_scope = Filter::from(Scope::Project {
        project: Path::new("/repo"),
        checkout: Path::new("/repo-wt"),
    });
    let project_stale: Vec<_> = [
        &main_row,
        &sibling_server,
        &worktree_row,
        &legacy_row,
        &other_repo,
    ]
    .into_iter()
    .map(|entry| project_scope.acts_on(entry, Disposition::Stale))
    .collect();
    let project_untrusted: Vec<_> = [
        &main_row,
        &sibling_server,
        &worktree_row,
        &legacy_row,
        &other_repo,
    ]
    .into_iter()
    .map(|entry| project_scope.acts_on(entry, Disposition::Untrusted))
    .collect();

    assert_eq!(checkout_stale, vec![true, true, false, false]);
    assert_eq!(checkout_untrusted, vec![true, true, true, false]);
    assert_eq!(server_stale, vec![true, false, false]);
    assert_eq!(server_untrusted, vec![true, false, false]);
    assert_eq!(project_stale, vec![false, false, false, false, false]);
    assert_eq!(project_untrusted, vec![true, true, true, true, false]);
    assert!(!checkout_scope.acts_on(&main_row, Disposition::Current));
    assert!(!project_scope.acts_on(&main_row, Disposition::Current));
}

struct Cleanup(Vec<PathBuf>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        for dir in &self.0 {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn reconciled_records(entry: &Entry) -> Vec<serde_json::Value> {
    let log_path = crate::disk::paths::rimz_home().join("logs/lsp.log.jsonl");
    std::fs::read_to_string(&log_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|record| {
            record["event"] == "reconciled"
                && record["root"] == json!(entry.root)
                && record["server"] == entry.server
        })
        .collect()
}

#[test]
fn forced_retire_without_exiting_true_records_failed_and_skips_exit_wait() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    let root = tempfile::tempdir().unwrap();
    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid).unwrap();
    let mut entry = sample_entry(&root.path().to_string_lossy(), None, "rust", "h");
    entry.nonce = "old-broker".into();
    entry.broker_pid = pid;
    entry.broker_start_token = token;

    let dir = registry::directory(&entry.root, &entry.server).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let _cleanup = Cleanup(vec![dir.clone()]);
    let listener = UnixListener::bind(dir.join("sock")).unwrap();
    let broker_thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["op"], "retire");
        assert_eq!(request["reason"], "untrusted");
        writeln!(
            stream,
            r#"{{"ok":true,"exiting":false,"nonce":"old-broker"}}"#
        )
        .unwrap();
    });

    let started = Instant::now();
    let mut report = Report::default();
    reconcile_entry(&entry, Disposition::Untrusted, &mut report);
    let elapsed = started.elapsed();
    broker_thread.join().unwrap();

    assert!(
        elapsed < Duration::from_secs(2),
        "forced retire without exiting:true must skip the 5s exit wait (took {elapsed:?})"
    );
    assert!(
        report.stopped.is_empty(),
        "ignored forced stop must not report the broker as stopped: {:?}",
        report.stopped
    );
    assert_eq!(
        report.warnings.len(),
        1,
        "expected one warning: {:?}",
        report.warnings
    );
    assert!(
        report.warnings[0].contains("ignored forced stop")
            && report.warnings[0].contains("rimz lsp stop"),
        "warning must tell the operator the broker ignored the forced stop and `rimz lsp stop` ends it: {}",
        report.warnings[0]
    );
    let records = reconciled_records(&entry);
    assert_eq!(
        records.len(),
        1,
        "expected one reconciled record: {records:?}"
    );
    assert_eq!(
        records[0]["details"]["outcome"], "failed",
        "ignored forced stop must record outcome `failed`: {records:?}"
    );
}

#[test]
fn reconcile_entry_records_unreachable_gone_and_error_reply_outcomes() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    let pid = std::process::id();
    let token = crate::proc::process_start_token(pid).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let make = |name: &str, broker_pid: u32, nonce: &str| {
        let mut entry = sample_entry(&temp.path().join(name).to_string_lossy(), None, "rust", "h");
        entry.broker_pid = broker_pid;
        entry.broker_start_token = token.clone();
        entry.nonce = nonce.into();
        entry
    };

    let live = make("live", pid, "n");
    let mut live_report = Report::default();
    reconcile_entry(&live, Disposition::Stale, &mut live_report);
    assert!(live_report.stopped.is_empty() && live_report.warnings.len() == 1);
    assert!(
        live_report.warnings[0]
            .starts_with(&format!("cannot reach rust for {}: ", live.root.display())),
        "{}",
        live_report.warnings[0]
    );
    let live_records = reconciled_records(&live);
    assert_eq!(live_records.len(), 1, "{live_records:?}");
    assert_eq!(live_records[0]["details"]["outcome"], "unreachable");
    assert!(live_records[0]["details"]["error"].is_string());

    let dead = make("dead", 0, "n");
    let mut dead_report = Report::default();
    reconcile_entry(&dead, Disposition::Stale, &mut dead_report);
    assert!(dead_report.stopped.is_empty() && dead_report.warnings.is_empty());
    let dead_records = reconciled_records(&dead);
    assert_eq!(dead_records.len(), 1, "{dead_records:?}");
    assert_eq!(dead_records[0]["details"]["outcome"], "gone");
    assert!(dead_records[0]["details"].get("error").is_none());

    let err_entry = make("err", pid, "err-broker");
    let dir = registry::directory(&err_entry.root, &err_entry.server).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let _cleanup = Cleanup(vec![dir.clone()]);
    let listener = UnixListener::bind(dir.join("sock")).unwrap();
    let broker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        writeln!(
            stream,
            r#"{{"ok":false,"error":{{"message":"busy refusing"}},"nonce":"err-broker"}}"#
        )
        .unwrap();
    });
    let mut err_report = Report::default();
    reconcile_entry(&err_entry, Disposition::Stale, &mut err_report);
    broker.join().unwrap();
    assert!(err_report.stopped.is_empty());
    assert_eq!(
        err_report.warnings,
        vec![format!(
            "cannot reconcile rust for {}: busy refusing",
            err_entry.root.display()
        )]
    );
    let err_records = reconciled_records(&err_entry);
    assert_eq!(err_records.len(), 1, "{err_records:?}");
    assert_eq!(err_records[0]["details"]["outcome"], "failed");
    assert_eq!(err_records[0]["details"]["error"], "busy refusing");
}

#[cfg(target_os = "linux")]
#[test]
fn foreign_namespace_gone_skips_unlinked_and_replaced_entries() {
    use std::os::unix::net::UnixListener;

    let current_ns = crate::proc::pid_namespace_id().unwrap();
    let foreign_token = format!("ns:{current_ns}9:42");
    let temp = tempfile::tempdir().unwrap();
    let unlinked_root = temp.path().join("unlinked");
    let replaced_root = temp.path().join("replaced");
    std::fs::create_dir_all(&unlinked_root).unwrap();
    std::fs::create_dir_all(&replaced_root).unwrap();
    let unlinked_root = std::fs::canonicalize(&unlinked_root).unwrap();
    let replaced_root = std::fs::canonicalize(&replaced_root).unwrap();

    let unlinked_dir = registry::directory(&unlinked_root, "rust").unwrap();
    let replaced_dir = registry::directory(&replaced_root, "rust").unwrap();
    let _cleanup = Cleanup(vec![unlinked_dir.clone(), replaced_dir.clone()]);
    std::fs::create_dir_all(&unlinked_dir).unwrap();
    std::fs::create_dir_all(&replaced_dir).unwrap();

    let holder_pid = std::process::id();
    let live_lease = registry::Lease {
        launch_id: None,
        pid: holder_pid,
        start_token: crate::proc::process_start_token(holder_pid).unwrap(),
        since_ms: 0,
    };

    let mut unlinked = sample_entry(&unlinked_root.to_string_lossy(), None, "rust", "h");
    unlinked.nonce = "stopped-nonce".into();
    unlinked.broker_pid = 999_999;
    unlinked.broker_start_token = foreign_token.clone();
    unlinked.leases = vec![live_lease.clone()];
    std::fs::write(
        unlinked_dir.join("entry.json"),
        serde_json::to_vec(&unlinked).unwrap(),
    )
    .unwrap();

    let mut replaced_old = sample_entry(&replaced_root.to_string_lossy(), None, "rust", "h");
    replaced_old.nonce = "old-nonce".into();
    replaced_old.broker_pid = 999_998;
    replaced_old.broker_start_token = foreign_token;
    replaced_old.leases = vec![live_lease];
    let mut replaced_new = replaced_old.clone();
    replaced_new.nonce = "new-nonce".into();
    let listener = UnixListener::bind(replaced_dir.join("sock")).unwrap();
    std::fs::write(
        replaced_dir.join("entry.json"),
        serde_json::to_vec(&replaced_new).unwrap(),
    )
    .unwrap();

    let empty = BTreeMap::new();
    let held = BTreeMap::from([(
        "rust".to_owned(),
        crate::trust::HeldItemRefusal::direct(
            crate::trust::ItemId::new(crate::trust::ItemKind::Lsp, "rust"),
            crate::trust::ItemState::New,
            None,
            None,
        ),
    )]);
    crate::proc::with_host_pid_ns_authority(false, || {
        let report = run(
            Scope::Checkout {
                checkout: &unlinked_root,
                project: &unlinked_root,
            },
            &empty,
            &held,
        )
        .unwrap();
        assert!(
            report.warnings.is_empty() && report.stopped.is_empty(),
            "force-stopped foreign-ns row with unlinked socket must be skipped without unreachable warnings: {report:?}"
        );
        assert!(registry::broker_is_gone(
            &unlinked,
            unlinked.broker_liveness()
        ));
        assert!(registry::broker_is_gone(
            &replaced_old,
            replaced_old.broker_liveness()
        ));
        assert!(
            !registry::broker_is_gone(&replaced_new, replaced_new.broker_liveness()),
            "foreign-ns row with listening socket and matching nonce is not gone"
        );

        let mut replaced_report = Report::default();
        reconcile_entry(&replaced_old, Disposition::Untrusted, &mut replaced_report);
        assert!(
            replaced_report.warnings.is_empty(),
            "replaced-nonce foreign-ns row must count as gone on RPC error: {replaced_report:?}"
        );
        assert!(wait_for_exit(&replaced_old));

        drop(listener);
        assert!(
            registry::broker_is_gone(&replaced_new, replaced_new.broker_liveness()),
            "foreign-ns row with refused socket must count as gone"
        );
        let started = Instant::now();
        assert!(wait_for_exit(&replaced_new));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "wait_for_exit must not wait out EXIT_WAIT on a refused foreign-ns socket"
        );
        let before = reconciled_records(&replaced_new).len();
        let killed_run = run(
            Scope::Checkout {
                checkout: &replaced_root,
                project: &replaced_root,
            },
            &empty,
            &held,
        )
        .unwrap();
        assert!(
            killed_run.warnings.is_empty() && killed_run.stopped.is_empty(),
            "run must skip refused foreign-ns socket cleanly: {killed_run:?}"
        );
        assert_eq!(
            reconciled_records(&replaced_new).len(),
            before,
            "run must not append a reconciled record for a killed host broker"
        );
        let mut killed_report = Report::default();
        reconcile_entry(&replaced_new, Disposition::Untrusted, &mut killed_report);
        assert!(
            killed_report.warnings.is_empty(),
            "refused foreign-ns socket must count as gone on RPC error: {killed_report:?}"
        );
        let after = reconciled_records(&replaced_new);
        assert_eq!(after.len(), before + 1, "{after:?}");
        assert_eq!(after[before]["details"]["outcome"], "gone");
    });
}

#[test]
fn reconcile_already_closing_waits_for_exit_without_reporting_stopped() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    let temp = tempfile::tempdir().unwrap();
    let run_case = |name: &str,
                    nonce: &str,
                    reply: &str,
                    disposition: Disposition|
     -> (Report, Vec<serde_json::Value>) {
        let mut entry = sample_entry(&temp.path().join(name).to_string_lossy(), None, "rust", "h");
        entry.broker_pid = 0;
        entry.nonce = nonce.into();
        let dir = registry::directory(&entry.root, &entry.server).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(vec![dir.clone()]);
        let listener = UnixListener::bind(dir.join("sock")).unwrap();
        let reply = reply.to_owned();
        let broker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            writeln!(stream, "{reply}").unwrap();
        });
        let mut report = Report::default();
        reconcile_entry(&entry, disposition, &mut report);
        broker.join().unwrap();
        let records = reconciled_records(&entry);
        (report, records)
    };

    let (closing_report, closing_records) = run_case(
        "closing",
        "closing-broker",
        r#"{"ok":true,"exiting":true,"already_closing":true,"nonce":"closing-broker"}"#,
        Disposition::Untrusted,
    );
    assert!(
        closing_report.stopped.is_empty(),
        "already_closing broker must not be credited as stopped: {:?}",
        closing_report.stopped
    );
    assert!(closing_report.exited);
    assert!(
        closing_report.warnings.is_empty(),
        "{:?}",
        closing_report.warnings
    );
    assert_eq!(closing_records.len(), 1, "{closing_records:?}");
    assert_eq!(closing_records[0]["details"]["outcome"], "gone");

    let (legacy_report, legacy_records) = run_case(
        "legacy",
        "legacy-broker",
        r#"{"ok":true,"exiting":true,"nonce":"legacy-broker"}"#,
        Disposition::Untrusted,
    );
    assert_eq!(legacy_report.stopped.len(), 1);
    assert_eq!(legacy_records.len(), 1, "{legacy_records:?}");
    assert_eq!(legacy_records[0]["details"]["outcome"], "stopped");
}
