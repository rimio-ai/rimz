use super::*;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[test]
fn no_args_default_to_ci() {
    assert_eq!(
        parse_args(&args(&[])).unwrap(),
        Action::Run {
            task: "ci",
            args: &[],
        },
    );
}

#[test]
fn root_help_is_first_class() {
    assert_eq!(parse_args(&args(&["--help"])).unwrap(), Action::Help(None));
    assert_eq!(parse_args(&args(&["-h"])).unwrap(), Action::Help(None));
    assert_eq!(parse_args(&args(&["help"])).unwrap(), Action::Help(None));
}

#[test]
fn task_help_does_not_run_the_task() {
    assert_eq!(
        parse_args(&args(&["test", "--help"])).unwrap(),
        Action::Help(Some("test")),
    );
    assert_eq!(
        parse_args(&args(&["help", "test"])).unwrap(),
        Action::Help(Some("test")),
    );
}

#[test]
fn unexpected_task_args_fail_instead_of_being_ignored() {
    let err = parse_args(&args(&["lint", "--package", "rimz"]))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("xtask `lint` takes no arguments"),
        "unexpected error: {err}"
    );
}

#[test]
fn test_forwards_filter_args() {
    let argv = args(&["test", "auth"]);

    assert_eq!(
        parse_args(&argv).unwrap(),
        Action::Run {
            task: "test",
            args: &argv[1..],
        },
    );
}

#[test]
fn test_forwards_exact_names_and_list_requests() {
    for argv in [
        args(&["test", "--name", "leaf", "--name=tests::full"]),
        args(&["test", "--list", "auth"]),
    ] {
        assert_eq!(
            parse_args(&argv).unwrap(),
            Action::Run {
                task: "test",
                args: &argv[1..],
            },
        );
    }
}

#[test]
fn test_archive_forwards_archive_args() {
    let argv = args(&[
        "test-archive",
        "--archive-file",
        "target/ci/archive.tar.zst",
    ]);

    assert_eq!(
        parse_args(&argv).unwrap(),
        Action::Run {
            task: "test-archive",
            args: &argv[1..],
        },
    );
}

#[test]
fn sandbox_forwards_the_command() {
    let argv = args(&["sandbox", "--", "target/debug/rimz", "--zellij", "doctor"]);

    assert_eq!(
        parse_args(&argv).unwrap(),
        Action::Run {
            task: "sandbox",
            args: &argv[1..],
        },
    );
}

#[test]
fn screenshot_accepts_subcommands() {
    let argv = args(&["screenshot", "scenario", "crates/rimz/scenarios/fleet.scn"]);

    assert_eq!(
        parse_args(&argv).unwrap(),
        Action::Run {
            task: "screenshot",
            args: &argv[1..],
        },
    );
}

#[test]
fn screenshot_subcommand_help_reaches_the_task_parser() {
    let argv = args(&["screenshot", "scenario", "--help"]);

    assert_eq!(
        parse_args(&argv).unwrap(),
        Action::Run {
            task: "screenshot",
            args: &argv[1..],
        },
    );
}

#[test]
fn palette_latency_forwards_probe_arguments() {
    let argv = args(&[
        "palette-latency",
        "--bin",
        "target/release/rimz",
        "--runs",
        "5",
        "--mode",
        "cards",
    ]);

    assert_eq!(
        parse_args(&argv).unwrap(),
        Action::Run {
            task: "palette-latency",
            args: &argv[1..],
        },
    );
    assert_eq!(
        parse_args(&args(&["palette-latency", "--help"])).unwrap(),
        Action::Help(Some("palette-latency")),
    );
}

#[test]
fn atlas_accepts_verbs_and_verb_help() {
    for argv in [
        args(&["atlas", "survey"]),
        args(&["atlas", "conform", "--ratchet"]),
        args(&["atlas", "conform", "--tighten"]),
        args(&["atlas", "conform", "--help"]),
        args(&["atlas", "survey", "--help"]),
        args(&["atlas", "index", "--help"]),
        args(&["atlas", "diff", "--help"]),
        args(&["atlas", "inspect", "--help"]),
    ] {
        assert_eq!(
            parse_args(&argv).unwrap(),
            Action::Run {
                task: "atlas",
                args: &argv[1..],
            },
        );
    }
}

#[test]
fn gate_accepts_the_read_only_check_flag() {
    let argv = args(&["gate", "--check"]);

    assert_eq!(
        parse_args(&argv).unwrap(),
        Action::Run {
            task: "gate",
            args: &argv[1..],
        },
    );
    assert_eq!(
        parse_args(&args(&["gate"])).unwrap(),
        Action::Run {
            task: "gate",
            args: &[],
        },
    );
}

#[test]
fn every_quiet_pass_task_is_a_real_task() {
    for task in QUIET_PASS_TASKS {
        assert!(task_info(task).is_some(), "unknown quiet-pass task: {task}");
    }
}

#[test]
fn profile_build_is_a_first_class_no_arg_task() {
    assert!(task_info("profile-build").is_some());
    assert_eq!(
        parse_args(&args(&["profile-build"])).unwrap(),
        Action::Run {
            task: "profile-build",
            args: &[],
        },
    );
}

#[test]
fn check_is_a_first_class_no_arg_task() {
    assert!(task_info("check").is_some());
    assert_eq!(
        parse_args(&args(&["check"])).unwrap(),
        Action::Run {
            task: "check",
            args: &[],
        },
    );
    assert!(
        parse_args(&args(&["check", "--package", "rimz"]))
            .unwrap_err()
            .to_string()
            .contains("takes no arguments")
    );
}

#[test]
fn cross_check_is_a_first_class_no_arg_task() {
    let info = task_info("cross-check").expect("cross-check must be registered");
    assert!(info.runs.contains("aarch64-apple-darwin"), "{}", info.runs);
    assert!(
        info.runs.contains("x86_64-unknown-linux-musl"),
        "{}",
        info.runs
    );
    assert!(
        info.runs.contains("aarch64-unknown-linux-gnu"),
        "{}",
        info.runs
    );
    assert_eq!(
        parse_args(&args(&["cross-check"])).unwrap(),
        Action::Run {
            task: "cross-check",
            args: &[],
        },
    );
    assert!(
        parse_args(&args(&["cross-check", "--target", "aarch64-apple-darwin"]))
            .unwrap_err()
            .to_string()
            .contains("takes no arguments")
    );
}

#[test]
fn support_report_is_a_first_class_no_arg_task() {
    assert!(task_info("support-report").is_some());
    assert_eq!(
        parse_args(&args(&["support-report"])).unwrap(),
        Action::Run {
            task: "support-report",
            args: &[],
        },
    );
    assert!(
        parse_args(&args(&["support-report", "--check"]))
            .unwrap_err()
            .to_string()
            .contains("takes no arguments")
    );
}

#[test]
fn sample_trim_is_registered_with_check_and_selector_arguments() {
    assert!(task_info("sample-trim").is_some());
    assert!(task_accepts_args("sample-trim"));
    assert_eq!(
        parse_args(&args(&["sample-trim"])).unwrap(),
        Action::Run {
            task: "sample-trim",
            args: &[],
        },
    );
    for argv in [
        args(&["sample-trim", "--check"]),
        args(&["sample-trim", "--dry-run"]),
        args(&["sample-trim", "codex/0.163.0"]),
        args(&["sample-trim", "--check", "codex/0.163.0"]),
        args(&["sample-trim", "--dry-run", "codex/0.163.0"]),
    ] {
        assert_eq!(
            parse_args(&argv).unwrap(),
            Action::Run {
                task: "sample-trim",
                args: &argv[1..],
            },
        );
    }
    assert_eq!(
        parse_args(&args(&["sample-trim", "--help"])).unwrap(),
        Action::Help(Some("sample-trim")),
    );
}

#[test]
fn support_diff_is_registered_with_from_and_to_arguments() {
    assert!(task_info("support-diff").is_some());
    assert!(task_accepts_args("support-diff"));
    let argv = args(&[
        "support-diff",
        "antigravity",
        "--from",
        "1.5.25",
        "--to",
        "1.5.29",
    ]);
    assert_eq!(
        parse_args(&argv).unwrap(),
        Action::Run {
            task: "support-diff",
            args: &argv[1..],
        },
    );
    assert_eq!(
        parse_args(&args(&["support-diff", "--help"])).unwrap(),
        Action::Help(Some("support-diff")),
    );
}

#[test]
fn capture_is_registered_with_adapter_scenario_out_and_dry_run_arguments() {
    assert!(task_info("capture").is_some());
    assert!(task_accepts_args("capture"));
    let argv = args(&[
        "capture",
        "grok",
        "--scenario",
        "turn_ends",
        "--out",
        "/tmp/out",
        "--dry-run",
        "--allow-real-login",
    ]);
    assert_eq!(
        parse_args(&argv).unwrap(),
        Action::Run {
            task: "capture",
            args: &argv[1..],
        },
    );
    assert_eq!(
        parse_args(&args(&["capture", "--help"])).unwrap(),
        Action::Help(Some("capture")),
    );
}

#[test]
fn fmt_accepts_whole_tree_fix_and_staged_modes() {
    assert!(task_info("fmt").is_some());
    assert_eq!(
        parse_args(&args(&["fmt"])).unwrap(),
        Action::Run {
            task: "fmt",
            args: &[],
        },
    );
    for flag in ["--fix", "--staged"] {
        let argv = args(&["fmt", flag]);
        let parsed = parse_args(&argv);
        assert!(parsed.is_ok(), "{flag} mode must be accepted: {parsed:?}");
        assert_eq!(
            parsed.unwrap(),
            Action::Run {
                task: "fmt",
                args: &argv[1..],
            },
        );
    }
}

#[test]
fn fmt_rejects_unknown_or_extra_arguments() {
    for argv in [
        args(&["--anything-else"]),
        args(&["--fix", "--staged"]),
        args(&["--fix", "--fix"]),
        args(&["--staged", "--anything-else"]),
        args(&["--staged", "--staged"]),
    ] {
        let root = tempfile::tempdir().unwrap();
        let err = dispatch("fmt", &argv, root.path()).unwrap_err();
        assert!(
            err.to_string()
                .contains("usage: cargo xtask fmt [--fix | --staged]"),
            "invalid fmt arguments must give usage: {err:#}"
        );
    }
}

#[test]
fn stress_is_registered_as_a_task_that_takes_arguments() {
    assert!(task_info("stress").is_some());
    assert!(task_accepts_args("stress"));
    let argv = args(&["stress", "doctor::mixed", "--copies", "10"]);
    assert_eq!(
        parse_args(&argv).unwrap(),
        Action::Run {
            task: "stress",
            args: &argv[1..],
        },
    );
    // No test name: the task's own parser refuses before anything is built.
    let err = dispatch("stress", &[], Path::new("."))
        .unwrap_err()
        .to_string();
    assert!(err.contains("stress requires a test name"), "{err}");
}

#[test]
fn reenter_decision_covers_test_tasks_default_help_non_test_and_in_session() {
    let valid_hidden = format!("{}=42", session::IN_SESSION_ARG);
    let cases: &[(&[&str], bool)] = &[
        // No arguments defaults to `ci`, which runs tests.
        (&[], true),
        // Every test-running task re-enters.
        (&["gate"], true),
        (&["gate", "--check"], true),
        (&["test"], true),
        (&["test", "auth"], true),
        (&["stress", "foo"], true),
        (&["coverage"], true),
        (&["ci"], true),
        (&["loop-tests"], true),
        (&["support-report"], true),
        (&["sample-trim"], true),
        (&["sample-trim", "--check"], true),
        (&["sample-trim", "--dry-run"], true),
        (&["sample-trim", "codex/0.163.0"], true),
        (
            &[
                "support-diff",
                "antigravity",
                "--from",
                "1.5.25",
                "--to",
                "1.5.29",
            ],
            true,
        ),
        (&["capture", "grok", "--out", "/tmp/out", "--dry-run"], true),
        // Help requests never re-enter.
        (&["-h"], false),
        (&["--help"], false),
        (&["help"], false),
        (&["help", "test"], false),
        (&["test", "--help"], false),
        (&["gate", "-h"], false),
        (&["ci", "--help"], false),
        (&["stress", "--help"], false),
        (&["support-report", "--help"], false),
        (&["sample-trim", "--help"], false),
        (&["support-diff", "--help"], false),
        (&["capture", "--help"], false),
        (&["cross-check", "--help"], false),
        // Non-test tasks never re-enter.
        (&["check"], false),
        (&["cross-check"], false),
        (&["lint"], false),
        (&["doc"], false),
        (&["build"], false),
        (&["perf"], false),
        (
            &["test-archive", "--archive-file", "archive.tar.zst"],
            false,
        ),
        (&["sandbox", "--", "true"], false),
        (&["checks"], false),
        (&["unknown-task"], false),
        // Inside the session, never re-enter again; bare hidden arg with pid behaves as plain
        // `ci`.
        (&[valid_hidden.as_str()], false),
        (&[valid_hidden.as_str(), "gate", "--check"], false),
        (&[valid_hidden.as_str(), "test", "auth"], false),
    ];

    let results: Vec<(&[&str], bool, bool)> = cases
        .iter()
        .map(|&(argv, expected)| {
            let owned = args(argv);
            let parsed = session::parse_in_session(&owned).unwrap();
            let (in_session, task_args) = match parsed {
                Some((_, rest)) => (true, rest),
                None => (false, owned.as_slice()),
            };
            let action = parse_args(task_args).unwrap();
            let actual = should_reenter_own_session(in_session, &action);
            (argv, actual, expected)
        })
        .collect();
    let mismatches: Vec<_> = results
        .into_iter()
        .filter(|(_, actual, expected)| actual != expected)
        .collect();
    assert!(
        mismatches.is_empty(),
        "reenter decision mismatches (argv, actual, expected): {mismatches:?}"
    );

    // Hidden argument with outer pid and no task parses to the default `ci` task.
    let bare_hidden = args(&[valid_hidden.as_str()]);
    let (_, task_args) = session::parse_in_session(&bare_hidden)
        .unwrap()
        .expect("valid hidden arg must enter session mode");
    assert_eq!(
        parse_args(task_args).unwrap(),
        Action::Run {
            task: "ci",
            args: &[],
        }
    );

    // Hidden argument typed by hand without `=<pid>` must fail rather than run in caller's session.
    let hand_typed = args(&[session::IN_SESSION_ARG]);
    assert!(
        session::parse_in_session(&hand_typed).is_err(),
        "bare hidden argument without outer pid must fail"
    );
}
