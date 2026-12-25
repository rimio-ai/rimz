//! Reconcile live language-server brokers against current effective configuration and trust.

use super::{
    Result, history,
    registry::{self, Entry, StopReason},
};
use crate::config::LspServerConfig;
use crate::proc::ProcessLiveness;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const RPC_TIMEOUT: Duration = Duration::from_secs(2);
const EXIT_WAIT: Duration = Duration::from_secs(5);

/// Which live registry entries and dispositions a reconcile pass acts on.
#[derive(Clone, Copy, Debug)]
pub enum Scope<'a> {
    /// Stale and untrusted rows at `checkout`, plus untrusted rows in every other checkout of
    /// `project` (`Entry.project == Some(project)`, or legacy `project: None` at `project`).
    Checkout {
        checkout: &'a Path,
        project: &'a Path,
    },
    /// Stale and untrusted rows for one server at `root` (used by `attach`, which narrows its
    /// config map).
    Server { root: &'a Path, server: &'a str },
    /// Untrusted rows only across `project` (`Entry.project == Some(project)`), plus `checkout`
    /// so legacy `project: None` rows are covered. Leaves stale machine-only servers running.
    Project {
        project: &'a Path,
        checkout: &'a Path,
    },
}

/// One broker that reconciliation stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconciledBroker {
    pub root: PathBuf,
    pub server: String,
}

/// Summary of one reconcile pass; warnings are returned as values for callers to present or log.
#[derive(Default, Debug)]
pub struct Report {
    pub stopped: Vec<ReconciledBroker>,
    pub warnings: Vec<String>,
}

/// How one registry row compares with current effective config and trust.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Disposition {
    Current,
    Stale,
    Untrusted,
}

/// Classify a live row as current when its server is present in effective config with the same
/// `settings_hash`, untrusted when it is absent or its hash differs and its name is in
/// `held_servers`, and stale otherwise.
pub(super) fn classify(
    entry: &Entry,
    servers: &BTreeMap<String, LspServerConfig>,
    held_servers: &BTreeMap<String, crate::trust::HeldItemRefusal>,
) -> Disposition {
    let current = servers
        .get(&entry.server)
        .is_some_and(|config| history::settings_hash(config) == entry.settings_hash);
    if current {
        return Disposition::Current;
    }
    if held_servers.contains_key(&entry.server) {
        Disposition::Untrusted
    } else {
        Disposition::Stale
    }
}

fn canonical_or_owned(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

enum CanonicalScope<'a> {
    Checkout { checkout: PathBuf, project: PathBuf },
    Server { root: PathBuf, server: &'a str },
    Project { project: PathBuf, checkout: PathBuf },
}

fn matches_project(entry: &Entry, project: &Path, checkout: &Path) -> bool {
    entry.project.as_deref() == Some(project)
        || entry.root == checkout
        || (entry.project.is_none() && entry.root == project)
}

impl<'a> CanonicalScope<'a> {
    fn from(scope: Scope<'a>) -> Self {
        match scope {
            Scope::Checkout { checkout, project } => Self::Checkout {
                checkout: canonical_or_owned(checkout),
                project: canonical_or_owned(project),
            },
            Scope::Server { root, server } => Self::Server {
                root: canonical_or_owned(root),
                server,
            },
            Scope::Project { project, checkout } => Self::Project {
                project: canonical_or_owned(project),
                checkout: canonical_or_owned(checkout),
            },
        }
    }

    fn acts_on(&self, entry: &Entry, disposition: Disposition) -> bool {
        match (self, disposition) {
            (_, Disposition::Current) => false,
            (Self::Checkout { checkout, .. }, Disposition::Stale) => entry.root == *checkout,
            (Self::Checkout { checkout, project }, Disposition::Untrusted) => {
                matches_project(entry, project, checkout)
            }
            (Self::Server { root, server }, Disposition::Stale | Disposition::Untrusted) => {
                entry.server == *server && entry.root == *root
            }
            (Self::Project { .. }, Disposition::Stale) => false,
            (Self::Project { project, checkout }, Disposition::Untrusted) => {
                matches_project(entry, project, checkout)
            }
        }
    }
}

fn broker_is_gone(entry: &Entry, liveness: ProcessLiveness) -> bool {
    match liveness {
        ProcessLiveness::Dead => true,
        ProcessLiveness::Live => false,
        ProcessLiveness::ForeignNamespace => {
            let Ok(directory) = registry::directory(&entry.root, &entry.server) else {
                return false;
            };
            if !directory.join("sock").exists() {
                return true;
            }
            std::fs::read(directory.join("entry.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Entry>(&bytes).ok())
                .is_some_and(|current| current.nonce != entry.nonce)
        }
    }
}

fn is_foreign_pid_ns(entry: &Entry, liveness: ProcessLiveness) -> bool {
    liveness == ProcessLiveness::ForeignNamespace
        || crate::workspace::record::project_root_is_foreign_pid_ns(
            entry.project.as_deref().unwrap_or(&entry.root),
        )
}

/// Reconcile live brokers whose row and disposition fall in `scope` against current effective
/// config and untrusted names. Never acquires `registry::lock`; broker RPCs and exit waits stay
/// bounded. A caller in a private PID namespace skips graceful retirement of stale brokers (since
/// it cannot spawn a host replacement), while still force-stopping trust-affected brokers.
pub fn run(
    scope: Scope<'_>,
    servers: &BTreeMap<String, LspServerConfig>,
    held_servers: &BTreeMap<String, crate::trust::HeldItemRefusal>,
) -> Result<Report> {
    let mut report = Report::default();
    let scope = CanonicalScope::from(scope);
    for entry in registry::read_entries()? {
        let disposition = classify(&entry, servers, held_servers);
        if !scope.acts_on(&entry, disposition) {
            continue;
        }
        let liveness = entry.broker_liveness();
        if broker_is_gone(&entry, liveness) {
            continue;
        }
        if disposition == Disposition::Stale && is_foreign_pid_ns(&entry, liveness) {
            continue;
        }
        reconcile_entry(&entry, disposition, &mut report);
    }
    Ok(report)
}

/// Run reconciliation and log per-broker warnings or a registry-read error via `tracing`.
pub(crate) fn run_logging(
    scope: Scope<'_>,
    servers: &BTreeMap<String, LspServerConfig>,
    held_servers: &BTreeMap<String, crate::trust::HeldItemRefusal>,
    context: &str,
) -> Report {
    match run(scope, servers, held_servers) {
        Ok(report) => {
            for warning in &report.warnings {
                tracing::warn!("{warning}");
            }
            report
        }
        Err(error) => {
            tracing::warn!(%error, "language-server reconcile failed {context}");
            Report::default()
        }
    }
}

fn reconcile_entry(entry: &Entry, disposition: Disposition, report: &mut Report) {
    let (body, disposition_label, reason) = match disposition {
        Disposition::Current => return,
        Disposition::Stale => (json!({"op": "retire"}), "stale", None),
        Disposition::Untrusted => (
            json!({"op": "retire", "reason": StopReason::Untrusted}),
            "untrusted",
            Some(StopReason::Untrusted),
        ),
    };
    let reply = registry::request(entry, &body, RPC_TIMEOUT);
    let outcome = match reply {
        Ok(reply) if reply["ok"] == true => {
            let exiting = reply["exiting"] == true;
            if exiting {
                if wait_for_exit(entry) {
                    report.stopped.push(ReconciledBroker {
                        root: entry.root.clone(),
                        server: entry.server.clone(),
                    });
                    if reason.is_some() {
                        "stopped"
                    } else {
                        "exiting"
                    }
                } else {
                    report.warnings.push(format!(
                        "{} for {} did not exit within {}s",
                        entry.server,
                        entry.root.display(),
                        EXIT_WAIT.as_secs()
                    ));
                    "timed_out"
                }
            } else if reason.is_some() {
                let message = "broker ignored forced stop; run `rimz lsp stop` to end it";
                report.warnings.push(format!(
                    "{} for {}: {message}",
                    entry.server,
                    entry.root.display()
                ));
                record_reconciled(entry, disposition_label, reason, "failed", Some(message));
                return;
            } else {
                "marked"
            }
        }
        Ok(reply) => {
            let message = reply["error"]["message"]
                .as_str()
                .unwrap_or("unexpected broker reply");
            report.warnings.push(format!(
                "cannot reconcile {} for {}: {message}",
                entry.server,
                entry.root.display()
            ));
            record_reconciled(entry, disposition_label, reason, "failed", Some(message));
            return;
        }
        Err(error) => {
            if broker_is_gone(entry, entry.broker_liveness()) {
                "gone"
            } else {
                let message = error.to_string();
                report.warnings.push(format!(
                    "cannot reach {} for {}: {message}",
                    entry.server,
                    entry.root.display()
                ));
                record_reconciled(
                    entry,
                    disposition_label,
                    reason,
                    "unreachable",
                    Some(&message),
                );
                return;
            }
        }
    };
    record_reconciled(entry, disposition_label, reason, outcome, None);
}

fn wait_for_exit(entry: &Entry) -> bool {
    let started = Instant::now();
    loop {
        if broker_is_gone(entry, entry.broker_liveness()) {
            return true;
        }
        if started.elapsed() >= EXIT_WAIT {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn record_reconciled(
    entry: &Entry,
    disposition: &str,
    reason: Option<StopReason>,
    outcome: &str,
    error: Option<&str>,
) {
    let mut details = json!({
        "broker_pid": entry.broker_pid,
        "disposition": disposition,
        "outcome": outcome,
    });
    if let Some(reason) = reason {
        details["reason"] = json!(reason);
    }
    if let Some(error) = error {
        details["error"] = json!(error);
    }
    crate::diag::lsp::append(&crate::diag::lsp::Record {
        at: jiff::Timestamp::now(),
        root: entry.root.clone(),
        server: entry.server.clone(),
        event: "reconciled".into(),
        details,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::history;
    use serde_json::json;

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
        let servers_with =
            |name: &str, cfg: LspServerConfig| BTreeMap::from([(name.to_owned(), cfg)]);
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

        let checkout_scope = CanonicalScope::from(Scope::Checkout {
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

        let server_scope = CanonicalScope::from(Scope::Server {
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

        let project_scope = CanonicalScope::from(Scope::Project {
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
            // Older broker ignores `reason` and answers exiting: false.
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
            let mut entry =
                sample_entry(&temp.path().join(name).to_string_lossy(), None, "rust", "h");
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
        // Bind then drop so `sock` stays on disk (ECONNREFUSED immediately) while `entry.json`
        // carries the replacement nonce.
        let listener = UnixListener::bind(replaced_dir.join("sock")).unwrap();
        drop(listener);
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
            assert!(broker_is_gone(&unlinked, unlinked.broker_liveness()));
            assert!(broker_is_gone(
                &replaced_old,
                replaced_old.broker_liveness()
            ));
            assert!(
                !broker_is_gone(&replaced_new, replaced_new.broker_liveness()),
                "foreign-ns row with live socket path and matching nonce is not gone"
            );

            // A stale snapshot whose socket was taken over by a replacement nonce is also gone
            // if the request fails mid-flight or during exit wait.
            let mut replaced_report = Report::default();
            reconcile_entry(&replaced_old, Disposition::Untrusted, &mut replaced_report);
            assert!(
                replaced_report.warnings.is_empty(),
                "replaced-nonce foreign-ns row must count as gone on RPC error: {replaced_report:?}"
            );
            assert!(wait_for_exit(&replaced_old));
        });
    }
}
