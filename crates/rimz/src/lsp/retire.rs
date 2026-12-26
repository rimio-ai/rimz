use super::registry::{self, Entry, State};
use super::{Result, installed};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct Outcome {
    pub(crate) retired: usize,
    pub(crate) marked: usize,
    pub(crate) kept: usize,
    pub(crate) unchecked_installed: usize,
    pub(crate) unchecked_unknown_build: usize,
}

pub(crate) fn run() -> Outcome {
    let entries = match registry::read_entries() {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(%error, "language-server broker retirement scan failed");
            return Outcome::default();
        }
    };
    scan_with(
        entries,
        installed::build(),
        Entry::broker_is_alive,
        proc_build_id,
        retire_entry,
    )
}

#[cfg(target_os = "linux")]
fn proc_build_id(pid: u32) -> Option<String> {
    crate::build_id::of_file(std::path::Path::new(&format!("/proc/{pid}/exe"))).ok()
}

#[cfg(not(target_os = "linux"))]
fn proc_build_id(_pid: u32) -> Option<String> {
    None
}

fn broker_build_id(entry: &Entry, fallback: impl FnOnce(u32) -> Option<String>) -> Option<String> {
    entry
        .broker_build_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| fallback(entry.broker_pid))
}

fn scan_with(
    mut entries: Vec<Entry>,
    installed: Option<String>,
    alive: impl Fn(&Entry) -> bool,
    proc_build: impl Fn(u32) -> Option<String>,
    mut act: impl FnMut(Entry, String, &str, &mut Outcome),
) -> Outcome {
    let mut outcome = Outcome::default();
    entries.retain(&alive);
    if entries.is_empty() {
        return outcome;
    }
    let Some(installed) = installed else {
        outcome.unchecked_installed = entries.len();
        return outcome;
    };
    for entry in entries {
        let Some(build) = broker_build_id(&entry, &proc_build) else {
            if alive(&entry) {
                outcome.unchecked_unknown_build += 1;
            }
            continue;
        };
        if build == installed || !alive(&entry) {
            continue;
        }
        act(entry, build, &installed, &mut outcome);
    }
    outcome
}

fn retire_entry(entry: Entry, build: String, installed: &str, outcome: &mut Outcome) {
    let reply = registry::request(
        &entry,
        &serde_json::json!({"op": "retire"}),
        Duration::from_secs(2),
    )
    .ok();
    let decision = apply_retire_reply(
        reply.as_ref(),
        || {
            kill_legacy(&entry).unwrap_or_else(|error| {
                tracing::warn!(broker_pid = entry.broker_pid, %error, "legacy broker retirement failed");
                Fallback::Kept
            })
        },
        outcome,
    );
    crate::diag::lsp::append(&crate::diag::lsp::Record {
        at: jiff::Timestamp::now(),
        root: entry.root,
        server: entry.server,
        event: "retired".into(),
        details: serde_json::json!({"broker_pid": entry.broker_pid, "build": build, "installed": installed, "outcome": decision}),
    });
}

fn apply_retire_reply(
    reply: Option<&serde_json::Value>,
    fallback: impl FnOnce() -> Fallback,
    outcome: &mut Outcome,
) -> &'static str {
    let ok_reply = reply.filter(|reply| reply["ok"] == true);
    if ok_reply.is_some_and(|reply| reply["already_closing"].as_bool() == Some(true)) {
        return "gone";
    }
    match ok_reply.and_then(|reply| reply["exiting"].as_bool()) {
        Some(true) => {
            outcome.retired += 1;
            "exiting"
        }
        Some(false) => {
            outcome.marked += 1;
            "marked"
        }
        None => match fallback() {
            Fallback::Killed => {
                outcome.retired += 1;
                "killed"
            }
            Fallback::Kept => {
                outcome.kept += 1;
                "kept"
            }
            Fallback::Gone => "gone",
        },
    }
}

fn kill_legacy(previous: &Entry) -> Result<Fallback> {
    let _lock = registry::lock()?;
    let directory = registry::directory(&previous.root, &previous.server)?;
    let Some(current) = registry::read_entry(&directory)? else {
        return Ok(Fallback::Gone);
    };
    let children = crate::proc::children(current.broker_pid);
    let decision = fallback_decision(previous, &current, previous.broker_is_alive(), &children);
    if decision != Fallback::Killed {
        return Ok(decision);
    }
    match nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(current.broker_pid as i32),
        nix::sys::signal::Signal::SIGKILL,
    ) {
        Ok(()) => {}
        Err(nix::errno::Errno::ESRCH) => return Ok(Fallback::Gone),
        Err(error) => return Err(std::io::Error::from(error).into()),
    }
    if !registry::wait_until(Duration::from_secs(3), || !current.broker_is_alive()) {
        return Ok(Fallback::Kept);
    }
    match std::fs::remove_file(directory.join("sock")) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(Fallback::Killed)
}

#[derive(Debug, PartialEq, Eq)]
enum Fallback {
    Killed,
    Kept,
    Gone,
}

fn fallback_decision(previous: &Entry, current: &Entry, alive: bool, children: &[u32]) -> Fallback {
    if !alive {
        return Fallback::Gone;
    }
    if previous.nonce == current.nonce
        && previous.broker_pid == current.broker_pid
        && crate::proc::start_tokens_compatible(
            &previous.broker_start_token,
            &current.broker_start_token,
        )
        && matches!(current.state, State::Dormant { .. })
        && current.server_pid.is_none()
        && current.attached.is_empty()
        && children.is_empty()
    {
        Fallback::Killed
    } else {
        Fallback::Kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::registry::{AttachedEditor, State};

    #[test]
    fn fallback_requires_the_same_live_dormant_childless_unattached_broker() {
        let previous: Entry = serde_json::from_value(serde_json::json!({"root": "/checkout", "server": "rust", "nonce": "n", "broker_pid": 7, "broker_start_token": "t", "server_pid": null, "server_start_token": null, "state": {"dormant": {"since_ms": 0, "reason": null}}, "started_at_ms": 0, "ready_at_ms": null, "estimate_bytes": 0, "settings_hash": "s", "request_count": 0, "last_request_at_ms": null, "peak_rss_kb": 0, "leases": []})).unwrap();
        let decisions: Vec<_> = (0..10)
            .map(|case| {
                let mut current = previous.clone();
                let mut alive = true;
                let mut children = Vec::new();
                match case {
                    0 => {}
                    1 => current.nonce = "other".into(),
                    2 => current.broker_pid = 8,
                    3 => current.broker_start_token = "reused".into(),
                    4 => alive = false,
                    5 => current.state = State::Ready,
                    6 => current.server_pid = Some(9),
                    7 => current.attached.push(AttachedEditor {
                        pid: 10,
                        name: None,
                        since_ms: 0,
                        open: Vec::new(),
                    }),
                    8 => children.push(9),
                    9 => {
                        current.broker_pid = 8;
                        alive = false;
                    }
                    _ => unreachable!(),
                }
                fallback_decision(&previous, &current, alive, &children)
            })
            .collect();
        assert_eq!(
            decisions,
            [
                Fallback::Killed,
                Fallback::Kept,
                Fallback::Kept,
                Fallback::Kept,
                Fallback::Gone,
                Fallback::Kept,
                Fallback::Kept,
                Fallback::Kept,
                Fallback::Kept,
                Fallback::Gone
            ]
        );
    }

    #[test]
    fn scan_prefers_entry_build_id_falls_back_to_proc_and_counts_unchecked() {
        let base: Entry = serde_json::from_value(serde_json::json!({
            "root": "/checkout",
            "server": "rust",
            "nonce": "n",
            "broker_pid": 1,
            "broker_start_token": "t",
            "server_pid": null,
            "server_start_token": null,
            "state": {"dormant": {"since_ms": 0, "reason": null}},
            "started_at_ms": 0,
            "ready_at_ms": null,
            "estimate_bytes": 0,
            "settings_hash": "s",
            "request_count": 0,
            "last_request_at_ms": null,
            "peak_rss_kb": 0,
            "leases": []
        }))
        .unwrap();
        let make = |pid: u32, build: Option<&str>| {
            let mut row = base.clone();
            row.broker_pid = pid;
            row.broker_build_id = build.map(str::to_owned);
            row
        };
        let entries = vec![
            make(10, Some("old-stamped")),
            make(11, None),
            make(12, None),
            make(13, Some("installed")),
        ];
        let mut acted = Vec::new();
        let outcome = scan_with(
            entries,
            Some("installed".into()),
            |_| true,
            |pid| match pid {
                10 => Some("installed".into()),
                11 => Some("old-proc".into()),
                12 | 13 => None,
                _ => unreachable!(),
            },
            |entry, build, _, outcome| {
                acted.push((entry.broker_pid, build));
                outcome.retired += 1;
            },
        );
        assert_eq!(
            acted,
            vec![(10, "old-stamped".to_owned()), (11, "old-proc".to_owned()),]
        );
        assert_eq!(outcome.retired, 2);
        assert_eq!(outcome.unchecked_installed, 0);
        assert_eq!(outcome.unchecked_unknown_build, 1);

        let no_installed = scan_with(
            vec![make(10, Some("old-stamped")), make(11, None)],
            None,
            |_| true,
            |_| unreachable!(),
            |_, _, _, _| unreachable!(),
        );
        assert_eq!(no_installed.unchecked_installed, 2);
        assert_eq!(no_installed.unchecked_unknown_build, 0);
    }

    #[test]
    fn apply_retire_reply_treats_already_closing_as_gone_and_legacy_as_retired() {
        let mut closing = Outcome::default();
        let decision = apply_retire_reply(
            Some(&serde_json::json!({"ok": true, "exiting": true, "already_closing": true})),
            || panic!("fallback must not run on ok reply"),
            &mut closing,
        );
        assert_eq!(decision, "gone");
        assert_eq!((closing.retired, closing.marked, closing.kept), (0, 0, 0));

        let mut legacy = Outcome::default();
        let decision = apply_retire_reply(
            Some(&serde_json::json!({"ok": true, "exiting": true})),
            || panic!("fallback must not run on ok reply"),
            &mut legacy,
        );
        assert_eq!(decision, "exiting");
        assert_eq!((legacy.retired, legacy.marked, legacy.kept), (1, 0, 0));
    }
}
