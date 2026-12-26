use super::{
    Result, history,
    registry::{self, Entry, StopReason},
};
use crate::config::LspServerConfig;
use crate::proc::ProcessLiveness;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const RPC_TIMEOUT: Duration = Duration::from_secs(2);
const EXIT_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug)]
pub enum Scope<'a> {
    Checkout {
        checkout: &'a Path,
        project: &'a Path,
    },
    Server {
        root: &'a Path,
        server: &'a str,
    },
    Project {
        project: &'a Path,
        checkout: &'a Path,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconciledBroker {
    pub root: PathBuf,
    pub server: String,
}

#[derive(Default, Debug)]
pub struct Report {
    pub stopped: Vec<ReconciledBroker>,
    pub(super) exited: bool,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Disposition {
    Current,
    Stale,
    Untrusted,
}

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

struct Filter<'a> {
    root: PathBuf,
    project: Option<PathBuf>,
    server: Option<&'a str>,
    include_stale: bool,
}

impl<'a> Filter<'a> {
    fn from(scope: Scope<'a>) -> Self {
        let include_stale = !matches!(scope, Scope::Project { .. });
        match scope {
            Scope::Checkout { checkout, project } | Scope::Project { project, checkout } => Self {
                root: canonical_or_owned(checkout),
                project: Some(canonical_or_owned(project)),
                server: None,
                include_stale,
            },
            Scope::Server { root, server } => Self {
                root: canonical_or_owned(root),
                project: None,
                server: Some(server),
                include_stale,
            },
        }
    }

    fn acts_on(&self, entry: &Entry, disposition: Disposition) -> bool {
        if self.server.is_some_and(|server| entry.server != server) {
            return false;
        }
        match disposition {
            Disposition::Current => false,
            Disposition::Stale => self.include_stale && entry.root == self.root,
            Disposition::Untrusted => {
                entry.root == self.root
                    || self.project.as_deref().is_some_and(|project| {
                        entry.project.as_deref() == Some(project)
                            || (entry.project.is_none() && entry.root == project)
                    })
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
            registry::read_entry(&directory)
                .ok()
                .flatten()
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

pub fn run(
    scope: Scope<'_>,
    servers: &BTreeMap<String, LspServerConfig>,
    held_servers: &BTreeMap<String, crate::trust::HeldItemRefusal>,
) -> Result<Report> {
    let mut report = Report::default();
    let scope = Filter::from(scope);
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
    let server = &entry.server;
    let root = entry.root.display();
    let (outcome, warning, error) = match registry::request(entry, &body, RPC_TIMEOUT) {
        Ok(reply) if reply["ok"] == true && reply["exiting"] == true => {
            let already_closing = reply["already_closing"].as_bool() == Some(true);
            if wait_for_exit(entry) {
                report.exited = true;
                if already_closing {
                    ("gone", None, None)
                } else {
                    report.stopped.push(ReconciledBroker {
                        root: entry.root.clone(),
                        server: entry.server.clone(),
                    });
                    let outcome = if reason.is_some() {
                        "stopped"
                    } else {
                        "exiting"
                    };
                    (outcome, None, None)
                }
            } else {
                let secs = EXIT_WAIT.as_secs();
                (
                    "timed_out",
                    Some(format!("{server} for {root} did not exit within {secs}s")),
                    None,
                )
            }
        }
        Ok(reply) if reply["ok"] == true && reason.is_some() => {
            let message = "broker ignored forced stop; run `rimz lsp stop` to end it";
            (
                "failed",
                Some(format!("{server} for {root}: {message}")),
                Some(message.into()),
            )
        }
        Ok(reply) if reply["ok"] == true => ("marked", None, None),
        Ok(reply) => {
            let message = reply["error"]["message"]
                .as_str()
                .unwrap_or("unexpected broker reply");
            (
                "failed",
                Some(format!("cannot reconcile {server} for {root}: {message}")),
                Some(message.into()),
            )
        }
        Err(error) => {
            let liveness = entry.broker_liveness();
            if broker_is_gone(entry, liveness)
                || (liveness == ProcessLiveness::ForeignNamespace
                    && matches!(
                        &error,
                        super::LspErr::Io(io)
                            if matches!(
                                io.kind(),
                                std::io::ErrorKind::ConnectionRefused
                                    | std::io::ErrorKind::NotFound
                            )
                    ))
            {
                ("gone", None, None)
            } else {
                let message = error.to_string();
                (
                    "unreachable",
                    Some(format!("cannot reach {server} for {root}: {message}")),
                    Some(message),
                )
            }
        }
    };
    report.warnings.extend(warning);
    record_reconciled(entry, disposition_label, reason, outcome, error.as_deref());
}

fn wait_for_exit(entry: &Entry) -> bool {
    registry::wait_until(EXIT_WAIT, || broker_is_gone(entry, entry.broker_liveness()))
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
#[path = "reconcile/tests.rs"]
mod tests;
