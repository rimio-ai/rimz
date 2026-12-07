use super::*;
use crate::config::TaskTarget;
use crate::disk::summary::FileSummary;
use crate::harness::signal::{
    ShellProcess, ShellProcessState, ShellProcessStatus, ShellStatus, WatchOutcome, WatchVerdict,
};
use crate::store::event::SignalSource;
use serde_json::Value;

fn task() -> TaskEntry {
    TaskEntry {
        wait: Some(TaskTarget {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            session: "session".into(),
            handle: "@coder#feat-x".to_owned(),
        }),
        ..TaskEntry::default()
    }
}

fn meta(_handle: &str) -> WaitMeta {
    WaitMeta {
        armed_at: "2026-01-01T14:02:00Z".parse().unwrap(),
        delay: None,
        reader: None,
        joined_until: None,
    }
}

fn now() -> Timestamp {
    "2026-01-01T14:20:00Z".parse().unwrap()
}

fn signal(name: &str, payload: Value) -> Signal {
    Signal {
        name: name.parse().unwrap(),
        payload: payload.as_object().unwrap().clone(),
        source: SignalSource::Cli,
        watch: None,
    }
}

fn assert_watch(verdict: WatchVerdict, label: &str) {
    let task = TaskEntry {
        watch: Some(crate::config::WatchSpec::Command("cargo test".to_owned())),
        ..task()
    };
    for output_path in [None, Some("/state/out/planner/wait-test.output".into())] {
        for output in ["", "  last line\nnext line  \n"] {
            let signal = Signal {
                watch: Some(WatchOutcome {
                    verdict: verdict.clone(),
                    output: output.to_owned(),
                    output_path: output_path.clone(),
                    summary: if output.is_empty() {
                        FileSummary::default()
                    } else {
                        FileSummary {
                            bytes: 24,
                            lines: 2,
                            tokens: 6,
                        }
                    },
                    readings: std::collections::BTreeMap::new(),
                    shell_status: None,
                }),
                ..signal("wait.test", serde_json::json!({}))
            };
            let path = match (&output_path, output.is_empty()) {
                (None, _) => "",
                (Some(_), true) => " · no output",
                (Some(_), false) => {
                    " · output: /state/out/planner/wait-test.output (<1k tokens, 2 lines)"
                }
            };
            assert_eq!(
                compose_wait(
                    "wait-test",
                    &task,
                    Some(&meta("@coder#feat-x")),
                    Evidence::Signal(&signal),
                    "  Inspect {{branch}}.\nKeep this line.  \n",
                    now(),
                ),
                format!(
                    "waited on `cargo test`\n{label}{path} [wait-test]\n\n  Inspect {{{{branch}}}}.\nKeep this line.  \n"
                )
            );
        }
    }
}

#[test]
fn wildcard_subscription_scope_uses_the_next_concrete_value() {
    for (path, suffix) in [(None, ""), (Some("/x"), " on /x")] {
        let mut task = task();
        task.signal = Some("pr.conflicted".to_owned());
        let mut matches = std::collections::BTreeMap::from([("branch".to_owned(), "*".to_owned())]);
        if let Some(path) = path {
            matches.insert("path".to_owned(), path.to_owned());
        }
        task.matches = Some(matches);
        let prompt = compose_wait(
            "any",
            &task,
            Some(&meta("@coder")),
            Evidence::Manual,
            "",
            now(),
        );
        assert_eq!(
            prompt.lines().next().unwrap(),
            format!("waited on pr.conflicted{suffix}")
        );
    }
}

#[test]
fn watch_exit_success_keeps_output_summary_path_and_note() {
    assert_watch(
        WatchVerdict::Exited {
            code: Some(0),
            elapsed_ms: 3_000,
        },
        "exit 0 after 3s",
    );
}

#[test]
fn watch_exit_failure_keeps_output_summary_path_and_note() {
    assert_watch(
        WatchVerdict::Exited {
            code: Some(1),
            elapsed_ms: 720_000,
        },
        "exit 1 after 12m",
    );
}

#[test]
fn watch_killed_by_signal_keeps_output_summary_path_and_note() {
    assert_watch(
        WatchVerdict::Exited {
            code: None,
            elapsed_ms: 3_000,
        },
        "killed by signal after 3s",
    );
}

#[test]
fn shell_status_renders_healthy_idle_stopped_and_degraded_wording() {
    let healthy_task = TaskEntry {
        watch: Some(crate::config::WatchSpec::Command(
            "cargo xtask gate".to_owned(),
        )),
        label: Some("full gate before PR".to_owned()),
        timeout: Some("20m".to_owned()),
        ..task()
    };
    let summary = FileSummary {
        bytes: 12_800,
        lines: 410,
        tokens: 3_200,
    };
    let healthy = Signal {
        watch: Some(WatchOutcome {
            verdict: WatchVerdict::Running {
                elapsed_ms: 4_800_000,
            },
            output: String::new(),
            output_path: Some("/state/out/planner/shell-quiet-fern.output".into()),
            summary,
            readings: std::collections::BTreeMap::new(),
            shell_status: Some(ShellStatus {
                output_grew_ago_secs: Some(60),
                processes: Some(ShellProcessStatus {
                    count: 7,
                    state: ShellProcessState::Running {
                        cpu_secs: 125,
                        idle_for_secs: None,
                    },
                    deepest: Some(ShellProcess {
                        command: "cargo nextest run --profile gate".to_owned(),
                        pid: 3_170_412,
                    }),
                }),
            }),
        }),
        ..signal("shell.shell-quiet-fern", serde_json::json!({}))
    };
    assert_eq!(
        compose_wait(
            "shell-quiet-fern",
            &healthy_task,
            Some(&meta("@coder#feat-x")),
            Evidence::Signal(&healthy),
            "",
            now(),
        ),
        "waited on `cargo xtask gate` · full gate before PR\n\
         still running after 1h 20m · output: /state/out/planner/shell-quiet-fern.output (~3.2k tokens, 410 lines) [shell-quiet-fern]\n\
         processes: 7 running · CPU 2m 05s in the last 20m · output last grew 1m ago\n\
         now running: `cargo nextest run --profile gate` (pid 3170412)\n\n\
         RimZ has not stopped it. Its outcome comes as a message when it exits, and the next status in 20m. Read the output file for progress. Do not start it again.\n\
         Stop it: rimz shell cancel shell-quiet-fern"
    );

    let idle = Signal {
        watch: Some(WatchOutcome {
            verdict: WatchVerdict::Running {
                elapsed_ms: 4_800_000,
            },
            output: String::new(),
            output_path: Some("/state/out/planner/shell-quiet-fern.output".into()),
            summary,
            readings: std::collections::BTreeMap::new(),
            shell_status: Some(ShellStatus {
                output_grew_ago_secs: Some(6_000),
                processes: Some(ShellProcessStatus {
                    count: 7,
                    state: ShellProcessState::Running {
                        cpu_secs: 0,
                        idle_for_secs: Some(6_000),
                    },
                    deepest: Some(ShellProcess {
                        command: "cargo nextest run --profile gate".to_owned(),
                        pid: 3_170_412,
                    }),
                }),
            }),
        }),
        ..signal("shell.shell-quiet-fern", serde_json::json!({}))
    };
    assert_eq!(
        compose_wait(
            "shell-quiet-fern",
            &healthy_task,
            Some(&meta("@coder#feat-x")),
            Evidence::Signal(&idle),
            "",
            now(),
        ),
        "waited on `cargo xtask gate` · full gate before PR\n\
         still running after 1h 20m · output: /state/out/planner/shell-quiet-fern.output (~3.2k tokens, 410 lines) [shell-quiet-fern]\n\
         processes: 7 running · no CPU and no new output in the last 1h 40m\n\
         now running: `cargo nextest run --profile gate` (pid 3170412)\n\n\
         RimZ has not stopped it. Its outcome comes as a message when it exits, and the next status in 20m. Read the output file for progress. Do not start it again.\n\
         Stop it: rimz shell cancel shell-quiet-fern"
    );

    let stopped_task = TaskEntry {
        watch: Some(crate::config::WatchSpec::Command(
            "set -euo pipefail; rimz stats --refresh".to_owned(),
        )),
        label: Some("verify user-path CLI runs (no rebuild)".to_owned()),
        timeout: Some("20m".to_owned()),
        ..task()
    };
    let stopped = Signal {
        watch: Some(WatchOutcome {
            verdict: WatchVerdict::Running {
                elapsed_ms: 24_000_000,
            },
            output: String::new(),
            output_path: Some("/state/out/planner/shell-clever-stone.output".into()),
            summary: FileSummary {
                bytes: 2_400,
                lines: 52,
                tokens: 600,
            },
            readings: std::collections::BTreeMap::new(),
            shell_status: Some(ShellStatus {
                output_grew_ago_secs: Some(23_940),
                processes: Some(ShellProcessStatus {
                    count: 5,
                    state: ShellProcessState::AllStopped {
                        stopped_for_secs: 23_940,
                    },
                    deepest: Some(ShellProcess {
                        command: "rimz stats --refresh".to_owned(),
                        pid: 3_168_125,
                    }),
                }),
            }),
        }),
        ..signal("shell.shell-clever-stone", serde_json::json!({}))
    };
    assert_eq!(
        compose_wait(
            "shell-clever-stone",
            &stopped_task,
            Some(&meta("@coder#feat-x")),
            Evidence::Signal(&stopped),
            "",
            now(),
        ),
        "waited on `set -euo pipefail; rimz stats --refresh` · verify user-path CLI runs (no rebuild)\n\
         stopped after 6h 40m · output: /state/out/planner/shell-clever-stone.output (<1k tokens, 52 lines) [shell-clever-stone]\n\
         processes: 5, all stopped by a signal for 6h 39m · no CPU and no new output since\n\
         now running: `rimz stats --refresh` (pid 3168125)\n\n\
         A stopped command does not resume on its own, so its outcome will not come unless it is continued or stopped. The next status comes in 20m. Do not start it again until you have stopped this one.\n\
         Stop it: rimz shell cancel shell-clever-stone"
    );

    // Unreadable target or zero live command processes omits process lines while keeping output
    // growth.
    let degraded = Signal {
        watch: Some(WatchOutcome {
            verdict: WatchVerdict::Running {
                elapsed_ms: 1_200_000,
            },
            output: String::new(),
            output_path: Some("/state/out/planner/shell-quiet-fern.output".into()),
            summary,
            readings: std::collections::BTreeMap::new(),
            shell_status: Some(ShellStatus {
                output_grew_ago_secs: Some(120),
                processes: None,
            }),
        }),
        ..signal("shell.shell-quiet-fern", serde_json::json!({}))
    };
    assert_eq!(
        compose_wait(
            "shell-quiet-fern",
            &healthy_task,
            Some(&meta("@coder#feat-x")),
            Evidence::Signal(&degraded),
            "",
            now(),
        ),
        "waited on `cargo xtask gate` · full gate before PR\n\
         still running after 20m · output: /state/out/planner/shell-quiet-fern.output (~3.2k tokens, 410 lines) [shell-quiet-fern]\n\
         output last grew 2m ago\n\n\
         RimZ has not stopped it. Its outcome comes as a message when it exits, and the next status in 20m. Read the output file for progress. Do not start it again.\n\
         Stop it: rimz shell cancel shell-quiet-fern"
    );

    let unmeasured_with_output = Signal {
        watch: Some(WatchOutcome {
            verdict: WatchVerdict::Running {
                elapsed_ms: 1_200_000,
            },
            output: String::new(),
            output_path: Some("/state/out/planner/shell-quiet-fern.output".into()),
            summary,
            readings: std::collections::BTreeMap::new(),
            shell_status: Some(ShellStatus {
                output_grew_ago_secs: Some(60),
                processes: Some(ShellProcessStatus {
                    count: 7,
                    state: ShellProcessState::RunningUnmeasured,
                    deepest: Some(ShellProcess {
                        command: "cargo nextest run --profile gate".to_owned(),
                        pid: 3_170_412,
                    }),
                }),
            }),
        }),
        ..signal("shell.shell-quiet-fern", serde_json::json!({}))
    };
    assert_eq!(
        compose_wait(
            "shell-quiet-fern",
            &healthy_task,
            Some(&meta("@coder#feat-x")),
            Evidence::Signal(&unmeasured_with_output),
            "",
            now(),
        ),
        "waited on `cargo xtask gate` · full gate before PR\n\
         still running after 20m · output: /state/out/planner/shell-quiet-fern.output (~3.2k tokens, 410 lines) [shell-quiet-fern]\n\
         processes: 7 running · output last grew 1m ago\n\
         now running: `cargo nextest run --profile gate` (pid 3170412)\n\n\
         RimZ has not stopped it. Its outcome comes as a message when it exits, and the next status in 20m. Read the output file for progress. Do not start it again.\n\
         Stop it: rimz shell cancel shell-quiet-fern"
    );

    let unmeasured_no_output = Signal {
        watch: Some(WatchOutcome {
            verdict: WatchVerdict::Running {
                elapsed_ms: 1_200_000,
            },
            output: String::new(),
            output_path: Some("/state/out/planner/shell-quiet-fern.output".into()),
            summary: FileSummary::default(),
            readings: std::collections::BTreeMap::new(),
            shell_status: Some(ShellStatus {
                output_grew_ago_secs: None,
                processes: Some(ShellProcessStatus {
                    count: 7,
                    state: ShellProcessState::RunningUnmeasured,
                    deepest: Some(ShellProcess {
                        command: "cargo nextest run --profile gate".to_owned(),
                        pid: 3_170_412,
                    }),
                }),
            }),
        }),
        ..signal("shell.shell-quiet-fern", serde_json::json!({}))
    };
    assert_eq!(
        compose_wait(
            "shell-quiet-fern",
            &healthy_task,
            Some(&meta("@coder#feat-x")),
            Evidence::Signal(&unmeasured_no_output),
            "",
            now(),
        ),
        "waited on `cargo xtask gate` · full gate before PR\n\
         still running after 20m · no output [shell-quiet-fern]\n\
         processes: 7 running\n\
         now running: `cargo nextest run --profile gate` (pid 3170412)\n\n\
         RimZ has not stopped it. Its outcome comes as a message when it exits, and the next status in 20m. Read the output file for progress. Do not start it again.\n\
         Stop it: rimz shell cancel shell-quiet-fern"
    );
}

#[test]
fn a_watch_check_in_names_its_condition_and_how_to_stop_it() {
    let task = TaskEntry {
        when: Some(vec!["ci=passed,failed && pr=merged".to_owned()]),
        timeout: Some("30m".to_owned()),
        ..task()
    };
    let legacy = Signal {
        watch: Some(WatchOutcome {
            verdict: WatchVerdict::NotMet {
                elapsed_ms: 1_800_000,
            },
            output: String::new(),
            output_path: None,
            summary: FileSummary::default(),
            readings: std::collections::BTreeMap::new(),
            shell_status: None,
        }),
        ..signal("watch.watch-test", serde_json::json!({}))
    };
    assert_eq!(
        compose_wait(
            "watch-test",
            &task,
            Some(&meta("@coder")),
            Evidence::Signal(&legacy),
            "",
            now()
        ),
        "waited on ci=passed,failed && pr=merged\nstill not met after 30m · still watching [watch-test]\n\nStop it: \
         rimz watch cancel watch-test"
    );
    let with_readings = Signal {
        watch: Some(WatchOutcome {
            verdict: WatchVerdict::NotMet {
                elapsed_ms: 1_800_000,
            },
            output: String::new(),
            output_path: None,
            summary: FileSummary::default(),
            readings: std::collections::BTreeMap::from([
                ("ci".to_owned(), Some("none".to_owned())),
                ("pr".to_owned(), None),
            ]),
            shell_status: None,
        }),
        ..signal("watch.watch-test", serde_json::json!({}))
    };
    assert_eq!(
        compose_wait(
            "watch-test",
            &task,
            Some(&meta("@coder")),
            Evidence::Signal(&with_readings),
            "",
            now()
        ),
        "waited on ci=passed,failed && pr=merged\nstill not met after 30m · still watching [watch-test]\nci: none\npr: unknown\n\nStop it: \
         rimz watch cancel watch-test"
    );
}

#[test]
fn a_watch_expiry_names_its_readings_and_legacy_signals_keep_the_old_text() {
    let task = TaskEntry {
        when: Some(vec!["ci=passed,failed && pr=merged".to_owned()]),
        ..task()
    };
    let expiry = Signal {
        watch: Some(WatchOutcome {
            verdict: WatchVerdict::TimedOut {
                elapsed_ms: 3_600_000,
            },
            output: String::new(),
            output_path: None,
            summary: FileSummary::default(),
            readings: std::collections::BTreeMap::from([
                ("ci".to_owned(), Some("none".to_owned())),
                ("pr".to_owned(), None),
            ]),
            shell_status: None,
        }),
        ..signal("watch.watch-test", serde_json::json!({}))
    };
    assert_eq!(
        compose_wait(
            "watch-test",
            &task,
            Some(&meta("@coder")),
            Evidence::Signal(&expiry),
            "",
            now()
        ),
        "waited on ci=passed,failed && pr=merged\ntimed out after 1h [watch-test]\nci: none\npr: unknown"
    );
    let legacy: Signal = serde_json::from_value(serde_json::json!({
        "name": "watch.watch-test",
        "payload": {},
        "source": "watch",
        "watch": {
            "result": "timed_out",
            "elapsed_ms": 3_600_000,
            "output": "",
            "output_path": null
        }
    }))
    .unwrap();
    assert_eq!(
        compose_wait(
            "watch-test",
            &task,
            Some(&meta("@coder")),
            Evidence::Signal(&legacy),
            "",
            now()
        ),
        "waited on ci=passed,failed && pr=merged\ntimed out after 1h [watch-test]"
    );
}

#[test]
fn watch_timeout_keeps_output_summary_path_and_note() {
    assert_watch(
        WatchVerdict::TimedOut {
            elapsed_ms: 3_540_000,
        },
        "timed out after 59m",
    );
}

#[test]
fn watch_lost_keeps_output_summary_path_and_note() {
    assert_watch(
        WatchVerdict::Lost {
            detail: "lock disappeared".to_owned(),
            elapsed_ms: 180_000,
        },
        "watcher died after 3m; the command may still be running or may have died with it",
    );
}

fn fired(name: &str, payload: Value) -> String {
    compose_wait(
        "wait-test",
        &task(),
        None,
        Evidence::Signal(&signal(name, payload)),
        "",
        now(),
    )
}

fn forge(extra: Value) -> Value {
    let mut payload = serde_json::json!({
        "branch": "check-multi",
        "checks_url": "https://github.com/rimio-ai/rimz/commit/88824c2c52b8/checks",
        "head": "88824c2c52b8f12ec95df2fbaf57d4fa2122ad87",
        "number": 729,
        "path": "/work/rimz-worktrees/check-multi",
        "repo": "gh:github.com:rimio-ai/rimz",
        "url": "https://github.com/rimio-ai/rimz/pull/729",
    });
    payload
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    payload
}

fn without(mut payload: Value, key: &str) -> Value {
    payload.as_object_mut().unwrap().remove(key);
    payload
}

#[test]
fn signal_uses_elapsed_time_and_carries_no_payload_line() {
    let signal = signal("ci.failed", forge(serde_json::json!({})));
    assert_eq!(
        compose_wait(
            "wait-test",
            &task(),
            Some(&meta("@coder#feat-x")),
            Evidence::Signal(&signal),
            "",
            now()
        ),
        "waited on ci.failed on check-multi #729 @88824c2\nfired after 18m [wait-test]"
    );
}

#[test]
fn builtin_signal_is_one_subject_line_from_its_full_payload() {
    let worktree = serde_json::json!({
        "name": "temp-env",
        "branch": "temp-env-branch",
        "path": "/work/rimz-worktrees/temp-env",
        "repo": "/work/rimz",
        "base": "main",
        "from_pr": 12,
        "branch_deleted": true,
    });
    let agent = serde_json::json!({
        "kind": "claude",
        "session": "sess-1",
        "status": "idle",
        "errored": false,
        "handle": "@coder",
        "parent": "@planner",
    });
    let team = serde_json::json!({
        "team": "recon",
        "instance": "recon#lane-loops",
        "member": "@coder#lane-loops",
        "members": [{"handle": "@coder#lane-loops", "status": "idle"}],
    });
    let stage = serde_json::json!({
        "team": "recon",
        "instance": "recon#lane-loops",
        "to": "Review",
        "by": "coder",
        "board": "/work/blackboard.md",
        "at": "2026-01-01T14:02:00Z",
        "from": "Implement",
        "owner": "reviewer",
        "note": "ready",
    });
    let behind =
        serde_json::json!({"state": "open", "pr_head": "abc", "base": "main", "behind_by": 3});
    let queue = serde_json::json!({
        "state": "open",
        "pr_head": "abc",
        "base": "main",
        "queued_at": "2026-01-01T14:02:00Z",
    });
    for (name, payload, subject) in [
        (
            "ci.passed",
            forge(serde_json::json!({})),
            "ci.passed on check-multi #729 @88824c2",
        ),
        (
            "ci.custom",
            forge(serde_json::json!({})),
            "ci.custom on check-multi #729 @88824c2",
        ),
        (
            "ci.failed",
            without(forge(serde_json::json!({})), "number"),
            "ci.failed on check-multi @88824c2",
        ),
        (
            "ci.failed",
            without(forge(serde_json::json!({})), "head"),
            "ci.failed on check-multi #729",
        ),
        (
            "ci.failed",
            forge(serde_json::json!({"head": "88824", "number": "729"})),
            "ci.failed on check-multi @88824",
        ),
        (
            "pr.opened",
            forge(serde_json::json!({"state": "open"})),
            "pr.opened on check-multi #729",
        ),
        (
            "pr.merged",
            forge(serde_json::json!({"state": "merged"})),
            "pr.merged on check-multi #729",
        ),
        (
            "pr.closed",
            forge(serde_json::json!({"state": "closed"})),
            "pr.closed on check-multi #729",
        ),
        (
            "pr.queued",
            forge(queue.clone()),
            "pr.queued on check-multi #729",
        ),
        (
            "pr.something",
            forge(behind.clone()),
            "pr.something on check-multi #729",
        ),
        (
            "pr.behind",
            forge(behind.clone()),
            "pr.behind on check-multi #729 · 3 behind main",
        ),
        (
            "pr.behind",
            without(forge(behind.clone()), "base"),
            "pr.behind on check-multi #729 · 3 behind",
        ),
        (
            "pr.behind",
            without(forge(behind.clone()), "behind_by"),
            "pr.behind on check-multi #729",
        ),
        (
            "pr.conflicted",
            forge(behind.clone()),
            "pr.conflicted on check-multi #729 · with main",
        ),
        (
            "pr.conflicted",
            without(forge(behind), "base"),
            "pr.conflicted on check-multi #729",
        ),
        (
            "pr.dequeued",
            forge(queue),
            "pr.dequeued on check-multi #729",
        ),
        (
            "trunk.moved",
            serde_json::json!({
                "trunk": "main",
                "from": "aa24051f00000000",
                "to": "1bcceb9f00000000",
                "repo": "/work/rimz",
            }),
            "trunk.moved on main aa24051..1bcceb9",
        ),
        (
            "trunk.moved",
            serde_json::json!({"trunk": "main", "to": "1bcceb9f00000000", "repo": "/work/rimz"}),
            "trunk.moved on main",
        ),
        (
            "worktree.created",
            without(worktree.clone(), "branch_deleted"),
            "worktree.created temp-env from main",
        ),
        (
            "worktree.removed",
            worktree.clone(),
            "worktree.removed temp-env · branch deleted",
        ),
        (
            "worktree.removed",
            {
                let mut kept = worktree.clone();
                kept["branch_deleted"] = false.into();
                kept
            },
            "worktree.removed temp-env",
        ),
        ("worktree.renamed", worktree, "worktree.renamed temp-env"),
        ("agent.idle", agent.clone(), "agent.idle @coder"),
        (
            "agent.ended",
            without(agent, "handle"),
            "agent.ended sess-1",
        ),
        ("team.idle", team.clone(), "team.idle recon#lane-loops"),
        (
            "team.waiting",
            team.clone(),
            "team.waiting recon#lane-loops",
        ),
        ("team.ended", team.clone(), "team.ended recon#lane-loops"),
        ("team.paused", team.clone(), "team.paused recon#lane-loops"),
        (
            "team.failed",
            team.clone(),
            "team.failed recon#lane-loops · @coder",
        ),
        (
            "team.failed",
            without(team, "member"),
            "team.failed recon#lane-loops",
        ),
        (
            "team.stage",
            stage.clone(),
            "team.stage recon#lane-loops · Implement -> Review",
        ),
        (
            "team.stage",
            without(stage, "from"),
            "team.stage recon#lane-loops · Review",
        ),
    ] {
        assert_eq!(
            fired(name, payload),
            format!("waited on {subject}\nfired [wait-test]"),
            "{name}"
        );
    }
}

#[test]
fn dequeued_pr_names_its_reason_and_keeps_the_queue_checks_line() {
    let dequeued = forge(serde_json::json!({
        "state": "open",
        "pr_head": "abc",
        "base": "main",
        "dequeued_at": "2026-01-01T14:02:00Z",
        "reason": "FAILED_CHECKS",
        "queue_checks_url": "https://github.com/rimio-ai/rimz/commit/feed/checks",
    }));
    for (payload, expected) in [
        (
            dequeued.clone(),
            "waited on pr.dequeued on check-multi #729 · FAILED_CHECKS\nfired [wait-test]\nqueue checks: https://github.com/rimio-ai/rimz/commit/feed/checks",
        ),
        (
            without(dequeued.clone(), "reason"),
            "waited on pr.dequeued on check-multi #729\nfired [wait-test]\nqueue checks: https://github.com/rimio-ai/rimz/commit/feed/checks",
        ),
        (
            without(dequeued, "queue_checks_url"),
            "waited on pr.dequeued on check-multi #729 · FAILED_CHECKS\nfired [wait-test]",
        ),
    ] {
        assert_eq!(fired("pr.dequeued", payload), expected);
    }
}

#[test]
fn custom_signal_prints_one_line_per_field_in_key_order() {
    assert_eq!(
        fired(
            "deploy.finished",
            serde_json::json!({
                "signal": "not-canonical",
                "env": "prod",
                "attempt": 2,
                "detail": {"a": 1},
                "log": "first\nsecond",
                "path": "/srv/app",
                "ok": null,
                "a\nkey": "x",
            })
        ),
        "waited on deploy.finished\nfired [wait-test]\n\"a\\nkey\": x\nattempt: 2\ndetail: {\"a\":1}\nenv: prod\nlog: \"first\\nsecond\"\nok: null\npath: /srv/app\nsignal: not-canonical"
    );
    assert_eq!(
        fired("deploy.finished", serde_json::json!({})),
        "waited on deploy.finished\nfired [wait-test]"
    );
}

#[test]
fn builtin_subject_quotes_a_segment_holding_a_line_break() {
    let broken = "x\ny";
    let payload = serde_json::json!({
        "branch": broken,
        "head": "88824\rc2c52b8",
        "number": 7,
        "base": broken,
        "behind_by": 3,
        "reason": broken,
        "queue_checks_url": broken,
        "trunk": broken,
        "from": broken,
        "to": broken,
        "name": broken,
        "handle": broken,
        "session": "s\rid",
        "instance": broken,
        "member": "x\ny#lane",
    });
    let q = r#""x\ny""#;
    for (name, payload, subject) in [
        (
            "ci.failed",
            payload.clone(),
            format!(r#"ci.failed on {q} #7 @"88824\rc""#),
        ),
        (
            "pr.behind",
            payload.clone(),
            format!("pr.behind on {q} #7 · 3 behind {q}"),
        ),
        (
            "pr.conflicted",
            payload.clone(),
            format!("pr.conflicted on {q} #7 · with {q}"),
        ),
        (
            "pr.dequeued",
            without(payload.clone(), "queue_checks_url"),
            format!("pr.dequeued on {q} #7 · {q}"),
        ),
        (
            "trunk.moved",
            payload.clone(),
            format!("trunk.moved on {q} {q}..{q}"),
        ),
        (
            "worktree.created",
            payload.clone(),
            format!("worktree.created {q} from {q}"),
        ),
        ("agent.idle", payload.clone(), format!("agent.idle {q}")),
        (
            "agent.idle",
            without(payload.clone(), "handle"),
            r#"agent.idle "s\rid""#.to_owned(),
        ),
        (
            "team.failed",
            payload.clone(),
            format!("team.failed {q} · {q}"),
        ),
        (
            "team.stage",
            payload.clone(),
            format!("team.stage {q} · {q} -> {q}"),
        ),
        (
            "team.stage",
            without(payload.clone(), "from"),
            format!("team.stage {q} · {q}"),
        ),
    ] {
        assert_eq!(
            fired(name, payload),
            format!("waited on {subject}\nfired [wait-test]"),
            "{name}"
        );
    }
    assert_eq!(
        fired("pr.dequeued", payload).lines().nth(2),
        Some(format!("queue checks: {q}").as_str())
    );
}

#[test]
fn condition_readings_print_one_line_each_and_name_a_missing_one() {
    let condition = crate::harness::when::ConditionEvidence {
        since: None,
        when: "team.stage=Done".to_owned(),
        hold: None,
        held_ms: 0,
        readings: std::collections::BTreeMap::from([
            ("team.stage".to_owned(), Some("Done".to_owned())),
            ("pr.state".to_owned(), None),
            ("a\rkey".to_owned(), Some("plain".to_owned())),
        ]),
    };
    assert_eq!(
        compose_wait(
            "ship",
            &task(),
            None,
            Evidence::Condition(&condition),
            "",
            now()
        ),
        "waited on team.stage=Done\nfired [ship]\n\"a\\rkey\": plain\npr.state: unknown\nteam.stage: Done"
    );
}

#[test]
fn delay_ends_with_name() {
    let meta = WaitMeta {
        delay: Some("30m".to_owned()),
        ..meta("@coder#feat-x")
    };
    assert_eq!(
        compose_wait(
            "wait-test",
            &task(),
            Some(&meta),
            Evidence::Scheduled,
            "",
            now()
        ),
        "waited 30m [wait-test]"
    );
    // A `loop fire --signal` of the same wait names the pretend signal in place of the delay.
    let pretend = signal("deploy.done", serde_json::json!({"env": "prod"}));
    assert_eq!(
        compose_wait(
            "wait-test",
            &task(),
            Some(&meta),
            Evidence::Signal(&pretend),
            "",
            now()
        ),
        "waited on deploy.done\nfired after 18m [wait-test]\nenv: prod"
    );
}

#[test]
fn scheduled_wait_without_metadata_does_not_fabricate_delay() {
    assert_eq!(
        compose_wait("wait-test", &task(), None, Evidence::Scheduled, "", now()),
        "scheduled wait\nfired [wait-test]"
    );
}

#[test]
fn clock_self_wait_names_its_local_time_and_condition_self_wait_its_elapsed_time() {
    let at: Timestamp = "2026-01-01T14:20:00Z".parse().unwrap();
    let clock = TaskEntry {
        fire_at: Some(at),
        ..task()
    };
    let local = at
        .to_zoned_datetime(crate::config::MachineConfig::load_lenient().time_zone())
        .strftime("%Y-%m-%d %H:%M")
        .to_string();
    assert_eq!(
        compose_wait(
            "wait-test",
            &clock,
            Some(&meta("@coder")),
            Evidence::Scheduled,
            "",
            now()
        ),
        format!("waited until {local} [wait-test]")
    );
    let condition = crate::harness::when::ConditionEvidence {
        since: None,
        when: "pr=merged".to_owned(),
        hold: None,
        held_ms: 0,
        readings: std::collections::BTreeMap::from([("pr".to_owned(), Some("merged".to_owned()))]),
    };
    let when = TaskEntry {
        when: Some(vec!["pr=merged".to_owned()]),
        ..task()
    };
    assert_eq!(
        compose_wait(
            "wait-test",
            &when,
            Some(&meta("@coder")),
            Evidence::Condition(&condition),
            "",
            now()
        ),
        "waited on pr=merged\nfired after 18m [wait-test]\npr: merged"
    );
}

#[test]
fn self_wait_headlines_end_with_the_label_and_loop_deliveries_do_not() {
    let labelled = |entry: TaskEntry| TaskEntry {
        label: Some("rebase once both land".to_owned()),
        ..entry
    };
    let delay = WaitMeta {
        delay: Some("30m".to_owned()),
        ..meta("@coder")
    };
    let condition = crate::harness::when::ConditionEvidence {
        since: None,
        when: "pr=merged".to_owned(),
        hold: None,
        held_ms: 0,
        readings: std::collections::BTreeMap::new(),
    };
    let at: Timestamp = "2026-01-01T14:20:00Z".parse().unwrap();
    let local = at
        .to_zoned_datetime(crate::config::MachineConfig::load_lenient().time_zone())
        .strftime("%Y-%m-%d %H:%M")
        .to_string();
    for (entry, meta, evidence, headline) in [
        (
            labelled(task()),
            delay.clone(),
            Evidence::Scheduled,
            "waited 30m · rebase once both land [wait-test]".to_owned(),
        ),
        (
            labelled(TaskEntry {
                fire_at: Some(at),
                ..task()
            }),
            meta("@coder"),
            Evidence::Scheduled,
            format!("waited until {local} · rebase once both land [wait-test]"),
        ),
        (
            labelled(TaskEntry {
                watch: Some(crate::config::WatchSpec::Command("cargo test".to_owned())),
                ..task()
            }),
            meta("@coder"),
            Evidence::Manual,
            "waited on `cargo test` · rebase once both land".to_owned(),
        ),
        (
            labelled(TaskEntry {
                when: Some(vec!["pr=merged".to_owned()]),
                ..task()
            }),
            meta("@coder"),
            Evidence::Condition(&condition),
            "waited on pr=merged · rebase once both land".to_owned(),
        ),
    ] {
        let body = compose_wait("wait-test", &entry, Some(&meta), evidence, "", now());
        assert_eq!(body.lines().next().unwrap(), headline, "{body}");
    }
    let loop_row = labelled(TaskEntry {
        when: Some(vec!["pr=merged".to_owned()]),
        ..task()
    });
    assert_eq!(
        compose_wait(
            "ship",
            &loop_row,
            None,
            Evidence::Condition(&condition),
            "",
            now()
        ),
        "waited on pr=merged\nfired [ship]"
    );
}

#[test]
fn watch_command_preview_preserves_both_ends() {
    let command = format!("cargo test {} --all-targets", "界".repeat(140));
    let task = TaskEntry {
        watch: Some(crate::config::WatchSpec::Command(command.clone())),
        ..task()
    };
    let body = compose_wait("wait-test", &task, None, Evidence::Manual, "", now());
    let headline = body.lines().next().unwrap();
    assert!(headline.starts_with("waited on `cargo test "));
    assert!(headline.ends_with(" --all-targets`"));
    assert!(headline.contains('…'));
    assert_eq!(headline.chars().count(), "waited on ``".len() + 120);
    assert_eq!(task.watch, Some(crate::config::WatchSpec::Command(command)));
}

#[test]
fn manual_watch_and_signal_name_subject_and_fire_by_hand() {
    for (task, expected) in [
        (
            TaskEntry {
                watch: Some(crate::config::WatchSpec::Command("cargo test".to_owned())),
                ..task()
            },
            "waited on `cargo test`\nfired by hand [wait-test]",
        ),
        (
            TaskEntry {
                signal: Some("ci.*".to_owned()),
                matches: Some([("branch".to_owned(), "feat-x".to_owned())].into()),
                ..task()
            },
            "waited on ci.* on feat-x\nfired by hand [wait-test]",
        ),
    ] {
        assert_eq!(
            compose_wait(
                "wait-test",
                &task,
                Some(&meta("@coder#feat-x")),
                Evidence::Manual,
                "",
                now()
            ),
            expected
        );
    }
}

#[test]
fn signal_note_is_verbatim_regardless_of_armer() {
    let signal = signal(
        "ci.passed",
        serde_json::json!({"branch":"feat-x","number":91}),
    );
    for handle in ["@planner#feat-x", "@coder#other"] {
        assert_eq!(
            compose_wait(
                "wait-test",
                &task(),
                Some(&meta(handle)),
                Evidence::Signal(&signal),
                "  the migration window is open\n{{branch}}  \n",
                now()
            ),
            "waited on ci.passed on feat-x #91\nfired after 18m [wait-test]\n\n  the migration window is open\n{{branch}}  \n"
        );
    }
}
