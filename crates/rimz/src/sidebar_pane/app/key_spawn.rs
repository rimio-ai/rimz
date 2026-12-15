//! Key effects that run a `rimz` command (`dd`'s close, the palette popup of
//! `:`, `o`, `O` and `.`, and sub-agent/peer reopens) on a worker thread, off
//! the views lock and the frame loop. A failed run (a non-zero exit, a spawn
//! error, or — for `dd`'s `rimz sidebar close`, which prints a refusal and
//! still exits 0 — a non-empty stderr line on exit 0) appends a
//! [`DiagEvent::SidebarKeyFailed`] record from the worker and sends a typed
//! [`Wakeup::Notice`] (or [`Wakeup::ReopenFinished`]) back to the pane.

use std::process::{Command, Stdio};
use std::sync::mpsc::SyncSender;

use crate::diag::DiagSink;
use crate::diag::record::{DiagEvent, SidebarKeyAction};
use crate::disk::paths::RuntimePaths;
use crate::ids::{MuxName, PaneId};
use crate::sidebar_pane::render::PaneNotice;

use super::input::Wakeup;

/// Action identity and diagnostic sink carried into a spawned key worker.
pub(super) struct SpawnReport {
    pub(super) action: SidebarKeyAction,
    pub(super) target: Option<String>,
    pub(super) diag: DiagSink,
    pub(super) reopen_id: Option<String>,
}

impl SpawnReport {
    /// Only `rimz sidebar close` prints a refusal on stderr and still exits 0;
    /// every other spawned command (for example `rimz agents resume` printing
    /// posture warnings) can write warnings to stderr on a clean exit.
    fn stderr_fails_on_zero(&self) -> bool {
        self.action == SidebarKeyAction::Close
    }
}

pub(super) fn palette_argv(
    args: &[String],
    session: &str,
    mux: MuxName,
    focus_pane: &PaneId,
    from_pane: Option<&PaneId>,
    client: Option<&str>,
) -> Vec<String> {
    let mut argv = vec!["palette".to_owned()];
    argv.extend_from_slice(args);
    argv.extend(["--popup", "--session-name", session, "--mux", mux.as_str()].map(str::to_owned));
    if mux == MuxName::Zellij {
        argv.extend(["--focus-pane".to_owned(), focus_pane.to_string()]);
    }
    if let Some(pane) = from_pane {
        argv.extend(["--from-pane".to_owned(), pane.to_string()]);
    }
    if let Some(client) = client {
        argv.extend(["--client".to_owned(), client.to_owned()]);
    }
    argv
}

/// `rimz sidebar close` for the card that owns `pane`.
pub(super) fn close_argv(pane: &PaneId, session: &str, mux: MuxName) -> Vec<String> {
    let pane = pane.to_string();
    [
        "sidebar",
        "close",
        "--pane",
        &pane,
        "--session-name",
        session,
        "--mux",
        mux.as_str(),
    ]
    .map(str::to_owned)
    .to_vec()
}

/// `rimz agents resume <session_id>` for a paneless reopenable child.
pub(super) fn reopen_argv(session_id: &str) -> Vec<String> {
    ["agents", "resume", session_id].map(str::to_owned).to_vec()
}

/// Run `rimz` with `argv` on a worker. The child inherits the host's
/// environment, which already carries no pane identity. When
/// `report.reopen_id` is `Some`, completion always reports
/// [`Wakeup::ReopenFinished`] so the view clears its in-flight mark and
/// surfaces any failure as a typed notice.
pub(super) fn spawn_rimz(
    runtime: &RuntimePaths,
    argv: Vec<String>,
    wake: Option<SyncSender<Wakeup>>,
    report: SpawnReport,
) {
    #[cfg(test)]
    {
        let _ = (runtime, wake, &report.diag);
        SPAWNED.with(|spawned| spawned.borrow_mut().push(argv));
        SPAWNED_REPORTS.with(|reports| {
            reports
                .borrow_mut()
                .push((report.action, report.target, report.reopen_id))
        });
    }
    #[cfg(not(test))]
    {
        let mut command = crate::child_process::command(crate::proc::rimz_exe());
        crate::child_process::anchor_detached_command(&mut command, runtime).args(argv);
        run_reporting(command, wake, report);
    }
}

/// Run `command` on a worker and report a failure to diagnostics and `wake`.
/// Only [`SidebarKeyAction::Close`] counts stderr on exit 0 (`rimz sidebar
/// close` prints a refusal there and still exits 0); every other action fails
/// only on a non-zero exit or spawn error. When `report.reopen_id` is `Some`,
/// every exit sends [`Wakeup::ReopenFinished`] with any failure notice attached.
fn run_reporting(mut command: Command, wake: Option<SyncSender<Wakeup>>, report: SpawnReport) {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    std::thread::spawn(move || {
        let error = match command.output() {
            Ok(output) => {
                let first = String::from_utf8_lossy(&output.stderr)
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map(str::to_owned);
                if output.status.success() {
                    first.filter(|_| report.stderr_fails_on_zero())
                } else {
                    Some(first.unwrap_or_else(|| format!("rimz exited with {}", output.status)))
                }
            }
            Err(err) => Some(format!("rimz did not start: {err}")),
        };
        let notice = error.map(|error| {
            report.diag.emit(DiagEvent::SidebarKeyFailed {
                action: report.action,
                target: report.target,
                error,
            });
            PaneNotice::Failed {
                action: report.action,
            }
        });
        if let Some(wake) = wake {
            if let Some(id) = report.reopen_id {
                let _ = wake.try_send(Wakeup::ReopenFinished { id, notice });
            } else if let Some(notice) = notice {
                let _ = wake.try_send(Wakeup::Notice(notice));
            }
        }
    });
}

#[cfg(test)]
type RecordedSpawnReport = (SidebarKeyAction, Option<String>, Option<String>);

#[cfg(test)]
thread_local! {
    static SPAWNED: std::cell::RefCell<Vec<Vec<String>>> = const { std::cell::RefCell::new(Vec::new()) };
    static SPAWNED_REPORTS: std::cell::RefCell<Vec<RecordedSpawnReport>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The argv each `spawn_rimz` on this thread ran, oldest first.
#[cfg(test)]
pub(super) fn take_spawned() -> Vec<Vec<String>> {
    SPAWNED.with(|spawned| std::mem::take(&mut *spawned.borrow_mut()))
}

/// The `(action, target, reopen_id)` each `spawn_rimz` on this thread carried,
/// oldest first.
#[cfg(test)]
pub(super) fn take_spawned_reports() -> Vec<RecordedSpawnReport> {
    SPAWNED_REPORTS.with(|reports| std::mem::take(&mut *reports.borrow_mut()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn palette_argv_adds_the_room_the_card_and_only_a_named_client() {
        let mode = strings(&["--mode", "commands"]);
        let own = PaneId::from_parts(MuxName::Tmux, "%1");
        let card = PaneId::from_parts(MuxName::Tmux, "%4");
        assert_eq!(
            palette_argv(
                &mode,
                "rimz-demo",
                MuxName::Tmux,
                &own,
                Some(&card),
                Some("/dev/pts/3")
            ),
            strings(&[
                "palette",
                "--mode",
                "commands",
                "--popup",
                "--session-name",
                "rimz-demo",
                "--mux",
                "tmux",
                "--from-pane",
                "tmux:%4",
                "--client",
                "/dev/pts/3",
            ])
        );
        assert_eq!(
            palette_argv(&mode, "rimz-demo", MuxName::Tmux, &own, None, None),
            strings(&[
                "palette",
                "--mode",
                "commands",
                "--popup",
                "--session-name",
                "rimz-demo",
                "--mux",
                "tmux",
            ])
        );
        let sidebar = PaneId::from_parts(MuxName::Zellij, "terminal_1");
        assert_eq!(
            palette_argv(&mode, "rimz-demo", MuxName::Zellij, &sidebar, None, None),
            strings(&[
                "palette",
                "--mode",
                "commands",
                "--popup",
                "--session-name",
                "rimz-demo",
                "--mux",
                "zellij",
                "--focus-pane",
                "zellij:terminal_1",
            ])
        );
    }

    #[test]
    fn close_argv_names_the_pane_and_the_room() {
        let pane = PaneId::from_parts(MuxName::Zellij, "terminal_3");
        assert_eq!(
            close_argv(&pane, "rimz-demo", MuxName::Zellij),
            strings(&[
                "sidebar",
                "close",
                "--pane",
                "zellij:terminal_3",
                "--session-name",
                "rimz-demo",
                "--mux",
                "zellij",
            ])
        );
    }

    #[test]
    fn a_run_reports_its_first_stderr_line_and_a_quiet_clean_one_nothing() {
        use crate::diag::record::DiagEvent;

        let dir = tempfile::tempdir().unwrap();
        let ws = crate::ids::WorkspaceId::from_project_root(dir.path());
        let diag = DiagSink::under(dir.path().to_path_buf(), ws, "rimz-test", None);
        let report = |action, target: Option<&str>, reopen_id: Option<&str>| SpawnReport {
            action,
            target: target.map(str::to_owned),
            diag: diag.clone(),
            reopen_id: reopen_id.map(str::to_owned),
        };
        let (wake, notices) = std::sync::mpsc::sync_channel(4);

        let mut failing = Command::new("sh");
        failing.args([
            "-c",
            "printf '\\nno client attached\\nsecond\\n' >&2; exit 2",
        ]);
        run_reporting(
            failing,
            Some(wake.clone()),
            report(SidebarKeyAction::Commands, None, None),
        );
        assert_eq!(
            notices.recv_timeout(Duration::from_secs(10)),
            Ok(Wakeup::Notice(PaneNotice::Failed {
                action: SidebarKeyAction::Commands,
            }))
        );

        let mut refused = Command::new("sh");
        refused.args([
            "-c",
            "echo 'sidebar close: pane tmux:%9 is not in session room; nothing was closed' >&2",
        ]);
        run_reporting(
            refused,
            Some(wake.clone()),
            report(SidebarKeyAction::Close, Some("@coder"), None),
        );
        assert_eq!(
            notices.recv_timeout(Duration::from_secs(10)),
            Ok(Wakeup::Notice(PaneNotice::Failed {
                action: SidebarKeyAction::Close,
            })),
            "a refusal printed before a clean exit still reaches the pane"
        );

        let mut reopen_err = Command::new("sh");
        reopen_err.args([
            "-c",
            "echo 'cannot reopen @coder: parent ended' >&2; exit 1",
        ]);
        run_reporting(
            reopen_err,
            Some(wake.clone()),
            report(SidebarKeyAction::Reopen, Some("@coder"), Some("child-1")),
        );
        assert_eq!(
            notices.recv_timeout(Duration::from_secs(10)),
            Ok(Wakeup::ReopenFinished {
                id: "child-1".into(),
                notice: Some(PaneNotice::Failed {
                    action: SidebarKeyAction::Reopen,
                }),
            })
        );

        let mut reopen_ok = Command::new("sh");
        reopen_ok.args(["-c", "true"]);
        run_reporting(
            reopen_ok,
            Some(wake.clone()),
            report(SidebarKeyAction::Reopen, Some("@coder"), Some("child-2")),
        );
        assert_eq!(
            notices.recv_timeout(Duration::from_secs(10)),
            Ok(Wakeup::ReopenFinished {
                id: "child-2".into(),
                notice: None,
            })
        );

        let mut reopen_warn = Command::new("sh");
        reopen_warn.args(["-c", "echo 'rimz: profile missing; resuming bare' >&2"]);
        run_reporting(
            reopen_warn,
            Some(wake.clone()),
            report(SidebarKeyAction::Reopen, Some("@coder"), Some("child-warn")),
        );
        assert_eq!(
            notices.recv_timeout(Duration::from_secs(10)),
            Ok(Wakeup::ReopenFinished {
                id: "child-warn".into(),
                notice: None,
            }),
            "a clean reopen that prints a warning on stderr must not report reopen failed"
        );

        // Even with no wake channel (dropped wakeup), the worker still writes R1.
        let mut dropped_wake = Command::new("sh");
        dropped_wake.args(["-c", "echo 'popup failed' >&2; exit 1"]);
        run_reporting(
            dropped_wake,
            None,
            report(SidebarKeyAction::Repeat, None, None),
        );

        let mut clean_warn = Command::new("sh");
        clean_warn.args(["-c", "echo 'rimz: posture note' >&2"]);
        run_reporting(
            clean_warn,
            Some(wake.clone()),
            report(SidebarKeyAction::Commands, None, None),
        );

        let mut clean = Command::new("sh");
        clean.args(["-c", "true"]);
        run_reporting(
            clean,
            Some(wake),
            report(SidebarKeyAction::NewAgent, None, None),
        );
        assert!(
            notices.recv_timeout(Duration::from_secs(10)).is_err(),
            "clean non-close runs (quiet or warning on stderr) send nothing and drop the sender"
        );

        let log_path = diag.log_path().expect("diag log path");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let events = loop {
            let text = std::fs::read_to_string(&log_path).unwrap_or_default();
            let parsed: Vec<DiagEvent> = text
                .lines()
                .map(|line| {
                    serde_json::from_str::<crate::diag::record::DiagEnvelope>(line)
                        .expect("diag envelope")
                        .event
                })
                .collect();
            if parsed.len() >= 4 || std::time::Instant::now() >= deadline {
                break parsed;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(events.len(), 4, "expected 4 failed key records: {events:?}");
        for expected in [
            DiagEvent::SidebarKeyFailed {
                action: SidebarKeyAction::Commands,
                target: None,
                error: "no client attached".into(),
            },
            DiagEvent::SidebarKeyFailed {
                action: SidebarKeyAction::Close,
                target: Some("@coder".into()),
                error: "sidebar close: pane tmux:%9 is not in session room; nothing was closed"
                    .into(),
            },
            DiagEvent::SidebarKeyFailed {
                action: SidebarKeyAction::Reopen,
                target: Some("@coder".into()),
                error: "cannot reopen @coder: parent ended".into(),
            },
            DiagEvent::SidebarKeyFailed {
                action: SidebarKeyAction::Repeat,
                target: None,
                error: "popup failed".into(),
            },
        ] {
            assert!(
                events.contains(&expected),
                "missing {expected:?} in {events:?}"
            );
        }
    }
}
