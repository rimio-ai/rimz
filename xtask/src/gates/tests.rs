use super::*;

#[test]
fn timed_out_capture_renders_extract_before_next_step() {
    let mut timeout = crate::runner::BudgetOverrun {
        summary: "xtask `test` exceeded its 8s budget after 8s: terminated `cargo nextest run`"
            .into(),
        next_step: "NEXT: rerun the slow step on its own".into(),
        output: "PASS [ 0.1s] ok\nFAIL [ 0.2s] broken\n".into(),
    };
    let error = capture_timeout_error(&timeout).to_string();
    assert_eq!(error.lines().next(), Some(timeout.summary.as_str()));
    assert!(error.contains("FAIL [ 0.2s] broken"), "{error}");
    assert!(!error.contains("PASS ["), "{error}");
    assert_eq!(error.lines().last(), Some(timeout.next_step.as_str()));
    timeout.output = "PASS [ 0.1s] ok\n   Compiling xtask\n".into();
    let error = capture_timeout_error(&timeout).to_string();
    assert!(
        error.contains("step printed nothing beyond progress lines"),
        "{error}"
    );
    assert!(!error.contains("command failed without output"));
    assert_eq!(error.lines().last(), Some(timeout.next_step.as_str()));
}

#[test]
fn semver_baseline_missing_matches_first_publish_error_only() {
    assert!(semver_registry_baseline_missing(
        b"error: failed to retrieve index\nCaused by:\n    rimz not found in registry (crates.io)"
    ));
    assert!(!semver_registry_baseline_missing(
        b"error: failed to retrieve index\nCaused by:\n    registry request failed"
    ));
}

#[test]
fn perf_hoists_no_run_ahead_of_the_bench_separator() {
    let args = |args: &[&str]| {
        perf_bench_args(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
    };
    assert_eq!(args(&["--", "--no-run"]), ["--no-run"]);
    assert_eq!(args(&["--no-run"]), ["--no-run"]);
    assert_eq!(args(&["--no-run", "--", "--no-run"]), ["--no-run"]);
    assert_eq!(
        args(&["--bench", "sidebar", "--", "--no-run", "fold"]),
        ["--bench", "sidebar", "--no-run", "--", "fold"]
    );
    assert_eq!(args(&["--", "fold"]), ["--", "fold"]);
    assert!(args(&[]).is_empty());
}

#[test]
fn gate_defaults_to_fixing_and_failing_fast() {
    let parse = |args: &[&str]| {
        parse_gate_options(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
    };
    let options = |fmt, keep_going| GateOptions { fmt, keep_going };
    assert_eq!(parse(&[]).unwrap(), options(FmtMode::Fix, false));
    assert_eq!(parse(&["--check"]).unwrap(), options(FmtMode::Check, false));
    assert_eq!(
        parse(&["--keep-going"]).unwrap(),
        options(FmtMode::Fix, true)
    );
    for both in [["--check", "--keep-going"], ["--keep-going", "--check"]] {
        assert_eq!(parse(&both).unwrap(), options(FmtMode::Check, true));
    }
    for rejected in [
        &["--fix"][..],
        &["--check", "--check"],
        &["--keep-going", "--keep-going"],
    ] {
        let err = parse(rejected).unwrap_err().to_string();
        assert!(err.contains("each at most once"), "{rejected:?}: {err}");
    }
}

#[test]
fn gate_failure_hint_repeats_the_invocation_that_ran() {
    let invocation = |fmt, keep_going| gate_invocation(GateOptions { fmt, keep_going });
    assert_eq!(invocation(FmtMode::Fix, false), "cargo xtask gate");
    assert_eq!(
        invocation(FmtMode::Check, false),
        "cargo xtask gate --check"
    );
    assert_eq!(
        invocation(FmtMode::Check, true),
        "cargo xtask gate --check --keep-going"
    );
}

#[test]
fn keep_going_reports_a_compile_failure_once() {
    let compile = "error[E0308]: mismatched types\nerror: could not compile `rimz` (lib) due to 1 previous error";
    assert_eq!(compile_cascade_source(compile, Some("lint")), Some("lint"));
    assert_eq!(compile_cascade_source(compile, None), None);
    let document = "error: could not document `rimz`";
    assert_eq!(compile_cascade_source(document, Some("lint")), None);
    let test_failure = "FAIL [ 0.1s] rimz::a\nerror: test run failed";
    assert_eq!(compile_cascade_source(test_failure, Some("lint")), None);
}

#[test]
fn deny_offline_enabled_only_for_truthy_flag() {
    assert!(deny_offline(Some("1")));
    assert!(deny_offline(Some("true")));
    assert!(!deny_offline(Some("0")));
    assert!(!deny_offline(Some("")));
    assert!(!deny_offline(None));
}

#[test]
fn deny_offline_is_a_global_option() {
    assert_eq!(
        deny_args(true),
        vec!["deny", "--offline", "check", "-D", "warnings"]
    );
    assert_eq!(deny_args(false), vec!["deny", "check", "-D", "warnings"]);
}

#[test]
fn install_host_lints_cover_both_non_test_feature_shapes() {
    assert!(!INSTALL_HOST_LINT_ARGS.contains(&"--features"));
    assert_eq!(
        INSTALL_DEV_HOST_LINT_ARGS
            .windows(2)
            .filter(|pair| pair[0] == "--features")
            .map(|pair| pair[1])
            .collect::<Vec<_>>(),
        ["sentry"]
    );
    for args in [INSTALL_HOST_LINT_ARGS, INSTALL_DEV_HOST_LINT_ARGS] {
        assert!(!args.contains(&"--all-features"));
        assert!(
            !args
                .iter()
                .any(|arg| arg.split(',').any(|feature| feature == "testkit"))
        );
        assert!(args.windows(2).any(|pair| pair == ["-D", "warnings"]));
    }
}

#[test]
fn cross_check_targets_cover_ci_matrix_with_locked_and_darwin_tests_only() {
    let pairs: Vec<(&str, bool)> = CROSS_TARGET_CHECKS
        .iter()
        .map(|check| (check.target, check.tests))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("aarch64-apple-darwin", false),
            ("aarch64-apple-darwin", true),
            ("x86_64-unknown-linux-musl", false),
            ("aarch64-unknown-linux-gnu", false),
        ]
    );
    for check in CROSS_TARGET_CHECKS {
        let args = check.args();
        assert!(args.starts_with(&["check", "-p", "rimz"]), "{args:?}");
        assert!(
            args.ends_with(&["--target", check.target, "--locked"]),
            "{args:?}"
        );
        assert_eq!(args.contains(&"--tests"), check.tests, "{args:?}");
    }
    assert_eq!(
        CROSS_TARGET_CHECKS
            .iter()
            .filter(|check| check.tests)
            .map(|check| check.target)
            .collect::<Vec<_>>(),
        vec!["aarch64-apple-darwin"]
    );
}

#[test]
fn trim_cargo_noise_drops_progress_and_keeps_diagnostics() {
    let output = "\
   Compiling foo v1.2.3
    Finished `dev` profile
     Running `cargo clippy`
        PASS [   0.002s] crate tests::already_passed
       START [   0.003s] crate tests::still_running


error[E0599]: no method named `run`


warning: unused variable
  --> src/x.rs:3:1
";

    assert_eq!(
        trim_cargo_noise(output),
        "\
error[E0599]: no method named `run`

warning: unused variable
  --> src/x.rs:3:1"
    );
}

// Captured from cargo 1.9x with rustc SIGKILLed directly, under sccache's
// text report, under sccache's silent exit 2, and a real type error.
#[test]
fn a_compile_without_diagnostics_reads_as_a_killed_compiler() {
    let killed = "\
error: could not compile `toy` (lib test)

Caused by:
  process didn't exit successfully: `rustc --crate-name toy` (signal: 9, SIGKILL: kill)
warning: build failed, waiting for other jobs to finish...
error: command `cargo test --no-run --message-format json-render-diagnostics` exited with code 101";
    let sccache_text = "\
sccache: Compile terminated by signal 9
error: could not compile `toy` (lib)

Caused by:
  process didn't exit successfully: `sccache clippy-driver --crate-name toy` (exit status: 2)";
    let sccache_bare = "\
error: could not compile `rimz` (lib test)

Caused by:
  process didn't exit successfully: `sccache rustc --crate-name rimz` (exit status: 2)";
    let real = "\
error[E0308]: mismatched types
 --> src/lib.rs:1:20
error: could not compile `toy` (lib test) due to 1 previous error
warning: build failed, waiting for other jobs to finish...
error: could not compile `toy` (lib) due to 1 previous error; 2 warnings emitted";

    for output in [killed, sccache_text, sccache_bare] {
        assert!(compiler_died_without_diagnostic(output), "{output}");
        assert!(
            failure_next_step("test", output, "cargo xtask gate").contains("rustc was killed"),
            "{output}"
        );
    }
    assert!(!compiler_died_without_diagnostic(real));
    assert!(!compiler_died_without_diagnostic(&format!(
        "{real}\n{sccache_bare}"
    )));
    assert!(!compiler_died_without_diagnostic(
        "Summary [   1.0s] 3 tests run: 2 passed, 1 failed"
    ));
}

// The first form is a recorded `cargo xtask test` run; the second is the same shim failing at a
// compile. Each path stands for a wrapper script whose target a sandbox `HOME` hides.
#[test]
fn a_wrapper_that_cannot_start_names_itself_not_the_memory_killer() {
    let probing = "\
error: failed to run `rustc` to learn about target-specific information

Caused by:
  process didn't exit successfully: `sccache /toolchain/bin/rustc - --crate-name ___` (exit status: 127)
  --- stderr
  /usr/local/bin/sccache: line 22: /tmp/sandbox/home/.cargo/bin/sccache: No such file or directory";
    let compiling = "\
/usr/local/bin/sccache: line 22: /tmp/sandbox/home/.cargo/bin/sccache: No such file or directory
error: could not compile `toy` (lib)

Caused by:
  process didn't exit successfully: `sccache rustc --crate-name toy` (exit status: 127)";
    for output in [probing, compiling] {
        assert_eq!(
            failure_next_step("test", output, "cargo xtask gate"),
            "NEXT: compiler wrapper `sccache` could not start; rerun without it: \
             `RIMZ_SCCACHE=off RUSTC_WRAPPER= cargo xtask gate`"
        );
    }

    let build_script = "\
error: failed to run custom build command for `toy v0.1.0`

Caused by:
  process didn't exit successfully: `/target/debug/build/toy/build-script-build` (exit status: 1)
  --- stderr
  sh: protoc: No such file or directory";
    assert_eq!(
        failure_next_step("test", build_script, "cargo xtask gate"),
        "NEXT: fix the test errors above, then rerun `cargo xtask gate`"
    );
}

#[test]
fn bounded_failure_output_keeps_the_first_and_final_diagnostics() {
    let output = format!(
        "error: first compiler diagnostic\n{}\nSummary: final failing test",
        "unhelpful middle output\n".repeat(1_000)
    );
    let bounded = bound_trimmed_output(output);

    assert!(bounded.starts_with("error: first compiler diagnostic"));
    assert!(bounded.contains("output truncated; showing final diagnostics"));
    assert!(bounded.ends_with("Summary: final failing test"));
}

#[test]
fn compact_failure_drops_default_profile_passes_before_bounding() {
    let mut output = (0..135)
        .map(|index| {
            format!(
                "        PASS [   0.002s] ({index}/135) rimz::integration tests::passing_{index}\n"
            )
        })
        .collect::<String>();
    output.push_str(
        "        FAIL [   0.010s] rimz::integration tests::broken\n\
             panic: expected durable record\n\
             Summary [   1.0s] 135 tests run: 134 passed, 1 failed\n",
    );

    let detail = failure_detail(&output);
    assert!(!detail.contains("PASS ["), "{detail}");
    assert!(detail.contains("FAIL ["), "{detail}");
    assert!(
        detail.contains("panic: expected durable record"),
        "{detail}"
    );
    assert!(detail.contains("1 failed"), "{detail}");
}

#[test]
fn extract_test_summary_reads_nextest_summary_line() {
    let output = "\
some setup line
Summary [   12.3s] 2611 tests run: 2611 passed, 42 skipped
";

    assert_eq!(
        extract_test_summary(output).as_deref(),
        Some("Summary [   12.3s] 2611 tests run: 2611 passed, 42 skipped")
    );
    assert_eq!(
        extract_test_summary("Summary [ 0.01s] 1 test run: 1 passed").as_deref(),
        Some("Summary [ 0.01s] 1 test run: 1 passed")
    );
    assert_eq!(
        extract_test_summary("cargo nextest: 1 passed, 42 skipped (0.01s)").as_deref(),
        Some("cargo nextest: 1 passed, 42 skipped (0.01s)")
    );
    assert_eq!(extract_test_summary("no summary here"), None);
}

#[test]
fn extract_test_summary_keeps_nextest_flaky_recap() {
    let output = "\
  TRY 1 FAIL [   0.003s] (───) rimz::integration backend::zellij::tab
    FLAKY 1/1 [   0.001s] printed by the test itself, before the summary
  TRY 2 PASS [   0.003s] (2/2) rimz::integration backend::zellij::tab
────────────
     Summary [   0.009s] 2 tests run: 2 passed (1 flaky), 0 skipped
   FLAKY 2/5 [   0.003s] (2/2) rimz::integration backend::zellij::tab
";

    assert_eq!(
        extract_test_summary(output).as_deref(),
        Some(
            "Summary [   0.009s] 2 tests run: 2 passed (1 flaky), 0 skipped\n\
                 FLAKY 2/5 [   0.003s] (2/2) rimz::integration backend::zellij::tab"
        )
    );
}

#[test]
fn extract_test_summary_strips_color_from_flaky_recap() {
    let output = "\
\x1b[33;1m  TRY 2 PASS\x1b[0m [   0.002s] (1/1) \x1b[35;1mfl\x1b[0m \x1b[34;1mflaky_one\x1b[0m
\x1b[32;1m     Summary\x1b[0m [   0.007s] \x1b[1m1\x1b[0m test run: \x1b[1m1\x1b[0m \x1b[32;1mpassed\x1b[0m (\x1b[1m1\x1b[0m \x1b[33;1mflaky\x1b[0m), \x1b[1m0\x1b[0m skipped
\x1b[33;1m   FLAKY 2/3\x1b[0m [   0.002s] (1/1) \x1b[35;1mfl\x1b[0m \x1b[34;1mflaky_one\x1b[0m
";

    assert_eq!(
        extract_test_summary(output).as_deref(),
        Some(
            "Summary [   0.007s] 1 test run: 1 passed (1 flaky), 0 skipped\n\
                 FLAKY 2/3 [   0.002s] (1/1) fl flaky_one"
        )
    );
}

#[test]
fn skip_report_rides_under_the_test_result() {
    let summary = "2 tests run: 2 passed, 0 skipped";
    let report = "self-skipped 1 test:\n  tmux not on PATH (1): one";
    let pass = || GateResult::Pass {
        note: Some(summary.to_owned()),
    };
    assert_eq!(pass().with_skip_report(None), pass());
    assert_eq!(
        pass().with_skip_report(Some(report.to_owned())),
        GateResult::Pass {
            note: Some(format!("{summary}\n{report}")),
        }
    );
    assert_eq!(
        GateResult::Fail {
            detail: "1 failed".to_owned(),
        }
        .with_skip_report(Some(report.to_owned())),
        GateResult::Fail {
            detail: format!("1 failed\n{report}"),
        }
    );
}

#[test]
fn a_denied_skip_fails_a_passing_run_and_keeps_its_report() {
    let passed =
        "2 tests run: 2 passed, 0 skipped\nself-skipped 1 test:\n  tmux not on PATH (1): one";
    let denied = "--deny-skips: 1 test self-skipped\n  tmux not on PATH (1): one\nfix";
    let pass = || GateResult::Pass {
        note: Some(passed.to_owned()),
    };
    assert_eq!(pass().denying_skips(None), pass());
    assert_eq!(
        pass().denying_skips(Some(denied.to_owned())),
        GateResult::Fail {
            detail: format!("{passed}\n{denied}"),
        }
    );
    assert_eq!(
        GateResult::Pass { note: None }.denying_skips(Some(denied.to_owned())),
        GateResult::Fail {
            detail: denied.to_owned(),
        }
    );
    assert_eq!(
        GateResult::Fail {
            detail: "1 failed".to_owned(),
        }
        .denying_skips(Some(denied.to_owned())),
        GateResult::Fail {
            detail: format!("1 failed\n{denied}"),
        }
    );
}

#[test]
fn failed_test_capture_saves_full_output_after_reports() {
    let dir = tempfile::tempdir().unwrap();
    let captured = test_capture(
        false,
        format!(
            "PASS [ 0.01s] progress\n{}\nmiddle diagnostic\n{}\n\x1b[31mFAIL\x1b[0m café\nSummary: 1 failed\n",
            "head diagnostic\n".repeat(1_000),
            "tail diagnostic\n".repeat(1_000),
        ),
    );
    let GateResult::Fail { detail } = captured_test_result(
        &captured,
        Some("self-skipped 1 test".to_owned()),
        Some("--deny-skips: refused".to_owned()),
        dir.path(),
    ) else {
        panic!("failed capture must fail");
    };
    let (excerpt, saved) = detail
        .rsplit_once("\nfull test output: ")
        .expect("saved output line");
    assert!(excerpt.ends_with("self-skipped 1 test\n--deny-skips: refused"));
    assert!(excerpt.contains("output truncated"));
    assert!(!excerpt.contains("PASS ["));
    assert!(!excerpt.contains("middle diagnostic"));
    let (path, counts) = saved.rsplit_once(" (").unwrap();
    let path = Path::new(path);
    assert!(path.is_absolute());
    assert_eq!(path.parent(), Some(dir.path()));
    assert!(
        path.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("rimz-xtask-test-")
    );
    assert_eq!(path.extension().unwrap(), "output");
    assert_eq!(fs::read(path).unwrap(), captured.output.as_bytes());
    assert_eq!(
        counts,
        format!(
            "{} lines, {} KB)",
            captured.output.lines().count(),
            captured.output.len().div_ceil(1024)
        )
    );
}

#[test]
fn failed_test_captures_get_unique_files() {
    let dir = tempfile::tempdir().unwrap();
    let captured = test_capture(false, "FAIL: same capture".to_owned());
    let first = captured_test_result(&captured, None, None, dir.path());
    let second = captured_test_result(&captured, None, None, dir.path());
    assert_ne!(first, second, "each result must name a distinct file");
    let files = fs::read_dir(dir.path())
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(files.len(), 2);
    for file in files {
        assert_eq!(fs::read(file.path()).unwrap(), captured.output.as_bytes());
    }
}

#[test]
fn passed_test_captures_save_nothing_even_with_denied_skips() {
    let dir = tempfile::tempdir().unwrap();
    let captured = test_capture(true, "Summary [ 0.1s] 1 test run: 1 passed\n".to_owned());
    for denied in [None, Some("--deny-skips: refused".to_owned())] {
        let report = Some("self-skipped 1 test".to_owned());
        assert_eq!(
            captured_test_result(&captured, report.clone(), denied.clone(), dir.path()),
            captured_result(&captured, Some(extract_test_summary))
                .with_skip_report(report)
                .denying_skips(denied),
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[test]
fn failed_test_capture_keeps_detail_when_save_fails() {
    let dir = tempfile::tempdir().unwrap();
    let captured = test_capture(
        false,
        "PASS [ 0.01s] progress\nFAIL: diagnostic\n".to_owned(),
    );
    let GateResult::Fail { detail } =
        captured_test_result(&captured, None, None, &dir.path().join("missing"))
    else {
        panic!("save failure must not hide the test failure");
    };
    assert!(
        detail.starts_with("FAIL: diagnostic\nfull test output: not saved ("),
        "{detail}"
    );
    assert!(detail.ends_with(')'));
    assert_eq!(detail.lines().count(), 2);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

fn test_capture(success: bool, output: String) -> Captured {
    test_capture_streams(success, String::new(), String::new(), output)
}

fn test_capture_streams(success: bool, stdout: String, stderr: String, output: String) -> Captured {
    use std::os::unix::process::ExitStatusExt;
    Captured {
        status: std::process::ExitStatus::from_raw(if success { 0 } else { 1 << 8 }),
        stdout,
        stderr,
        output,
    }
}

#[test]
fn fmt_gate_result_rejects_unstable_warning_on_stderr_even_on_exit_zero() {
    let warning = "Warning: can't set `wrap_comments = true`, unstable features are only available in nightly channel.\n";
    let captured =
        test_capture_streams(true, String::new(), warning.to_owned(), warning.to_owned());
    let GateResult::Fail { detail } = fmt_gate_result(&captured) else {
        panic!("unstable warning on stderr must fail even when rustfmt exits 0");
    };
    assert!(detail.contains("Comment wrapping did not run"), "{detail}");
    assert!(detail.contains("wrap_comments = true"), "{detail}");
}

#[test]
fn fmt_gate_result_ignores_marker_text_inside_stdout_diffs() {
    let diff = "Diff in xtask/src/rustfmt.rs:10:\n-const X: &str = \"unstable features are only available in nightly channel\";\n";
    let captured = test_capture_streams(false, diff.to_owned(), String::new(), diff.to_owned());
    let GateResult::Fail { detail } = fmt_gate_result(&captured) else {
        panic!("non-zero rustfmt exit must fail");
    };
    assert!(detail.contains("Diff in xtask/src/rustfmt.rs"), "{detail}");
    assert!(
        !detail.contains("Comment wrapping did not run"),
        "stdout diff must not trip the stderr warning guard: {detail}"
    );
}

#[test]
fn deny_skips_is_consumed_before_the_separator_and_never_forwarded() {
    let command = parse_test_command(&[
        "--deny-skips".to_owned(),
        "--profile".to_owned(),
        "gate".to_owned(),
        "--".to_owned(),
        "--deny-skips".to_owned(),
    ])
    .unwrap();
    assert!(command.deny_skips);
    assert_eq!(
        command.forwarded,
        ["--profile", "gate", "--", "--deny-skips"].map(str::to_owned)
    );
    assert!(!parse_test_command(&["auth".to_owned()]).unwrap().deny_skips);
}

#[test]
fn zero_match_detection_uses_nextest_exit_code_or_message() {
    assert!(nextest_matched_no_tests(Some(4), ""));
    assert!(nextest_matched_no_tests(
        Some(1),
        "error: no tests to run\n"
    ));
    assert!(!nextest_matched_no_tests(
        Some(1),
        "test failed for another reason"
    ));
}

#[test]
fn test_command_extracts_names_and_list_without_rewriting_nextest_args() {
    let command = parse_test_command(&[
        "--name".to_owned(),
        "leaf".to_owned(),
        "--name=tests::full".to_owned(),
        "-P".to_owned(),
        "gate".to_owned(),
        "auth".to_owned(),
    ])
    .unwrap();
    assert_eq!(
        command,
        TestCommand {
            names: vec!["leaf".to_owned(), "tests::full".to_owned()],
            forwarded: vec!["-P".to_owned(), "gate".to_owned(), "auth".to_owned()],
            list: false,
            deny_skips: false,
        }
    );

    let command = parse_test_command(&["--list".to_owned(), "auth".to_owned()]).unwrap();
    assert_eq!(
        command,
        TestCommand {
            names: Vec::new(),
            forwarded: vec!["auth".to_owned()],
            list: true,
            deny_skips: false,
        }
    );
}

#[test]
fn test_command_leaves_libtest_args_after_separator_untouched() {
    let command = parse_test_command(&[
        "auth".to_owned(),
        "--".to_owned(),
        "--name".to_owned(),
        "literal".to_owned(),
    ])
    .unwrap();
    assert_eq!(
        command.forwarded,
        ["auth", "--", "--name", "literal"].map(str::to_owned)
    );
    assert!(command.names.is_empty());
}

#[test]
fn test_command_rejects_missing_names_and_mixed_discovery_modes() {
    assert!(
        parse_test_command(&["--name".to_owned()])
            .unwrap_err()
            .to_string()
            .contains("requires a test name")
    );
    assert!(
        parse_test_command(&["--name=".to_owned()])
            .unwrap_err()
            .to_string()
            .contains("cannot be empty")
    );
    assert!(
        parse_test_command(&["--list".to_owned(), "--name=leaf".to_owned()])
            .unwrap_err()
            .to_string()
            .contains("does not combine")
    );
    assert!(
        parse_test_command(&[
            "--name=leaf".to_owned(),
            "--archive-file".to_owned(),
            "tests.tar.zst".to_owned(),
        ])
        .unwrap_err()
        .to_string()
        .contains("does not combine `--archive-file`")
    );
}

#[test]
fn test_command_rejects_package_flags_before_separator() {
    for args in [
        vec!["-p", "rimz-presence-zellij"],
        vec!["--package", "rimz-presence-zellij"],
        vec!["-primz-presence-zellij"],
        vec!["--package=rimz-presence-zellij"],
    ] {
        let owned: Vec<String> = args.into_iter().map(str::to_owned).collect();
        let err = parse_test_command(&owned).unwrap_err().to_string();
        assert!(
            err.contains("runs the whole workspace") && err.contains("-E 'package(<name>)'"),
            "unexpected error for {owned:?}: {err}"
        );
    }

    let allowed = parse_test_command(&[
        "-P".to_owned(),
        "live".to_owned(),
        "--profile=gate".to_owned(),
        "--partition".to_owned(),
        "count:1/3".to_owned(),
        "-E".to_owned(),
        "package(rimz-presence-zellij)".to_owned(),
        "--".to_owned(),
        "-p".to_owned(),
        "--package".to_owned(),
    ])
    .unwrap();
    assert_eq!(allowed.forwarded.len(), 10);
}

#[test]
fn exact_name_filterset_anchors_leaf_and_full_names() {
    assert_eq!(
        exact_name_filterset(&["leaf".to_owned(), "tests::full.name".to_owned()]),
        r"test(/(^|::)leaf$/) | test(/(^|::)tests::full\.name$/)"
    );
    assert_eq!(
        exact_name_filterset(&["unicode::café".to_owned()]),
        "test(/(^|::)unicode::café$/)"
    );
}

#[test]
fn list_step_forwards_only_nextest_profiles() {
    assert_eq!(
        nextest_profile_args(&[
            "auth".to_owned(),
            "-P".to_owned(),
            "live".to_owned(),
            "--profile=journey".to_owned(),
            "--no-capture".to_owned(),
            "--".to_owned(),
            "-P".to_owned(),
            "ignored".to_owned(),
        ]),
        ["-P", "live", "--profile=journey"].map(str::to_owned)
    );
}

#[test]
fn list_step_forwards_only_nextest_run_ignored_flags() {
    assert_eq!(
        nextest_run_ignored_args(&[
            "--run-ignored".to_owned(),
            "all".to_owned(),
            "--no-capture".to_owned(),
            "--run-ignored=only".to_owned(),
            "--".to_owned(),
            "--run-ignored".to_owned(),
            "default".to_owned(),
        ]),
        ["--run-ignored", "all", "--run-ignored=only"].map(str::to_owned)
    );
}

#[test]
fn sample_trim_args_accept_mode_and_existing_adapter_or_version_selectors() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("crates/rimz/tests/samples/codex/0.163.0")).unwrap();

    assert_eq!(
        parse_sample_trim_args(dir.path(), &[]).unwrap(),
        (SampleTrimMode::Trim, None)
    );
    assert_eq!(
        parse_sample_trim_args(dir.path(), &["--check".to_owned()]).unwrap(),
        (SampleTrimMode::Check, None)
    );
    assert_eq!(
        parse_sample_trim_args(dir.path(), &["--dry-run".to_owned()]).unwrap(),
        (SampleTrimMode::DryRun, None)
    );
    assert_eq!(
        parse_sample_trim_args(dir.path(), &["codex".to_owned()]).unwrap(),
        (SampleTrimMode::Trim, Some("codex".to_owned()))
    );
    assert_eq!(
        parse_sample_trim_args(
            dir.path(),
            &["--check".to_owned(), "codex/0.163.0".to_owned()]
        )
        .unwrap(),
        (SampleTrimMode::Check, Some("codex/0.163.0".to_owned()))
    );
    assert_eq!(
        parse_sample_trim_args(
            dir.path(),
            &["codex/0.163.0".to_owned(), "--check".to_owned()]
        )
        .unwrap(),
        (SampleTrimMode::Check, Some("codex/0.163.0".to_owned()))
    );
    assert_eq!(
        parse_sample_trim_args(
            dir.path(),
            &["--dry-run".to_owned(), "codex/0.163.0".to_owned()]
        )
        .unwrap(),
        (SampleTrimMode::DryRun, Some("codex/0.163.0".to_owned()))
    );
    assert_eq!(
        parse_sample_trim_args(
            dir.path(),
            &["codex/0.163.0".to_owned(), "--dry-run".to_owned()]
        )
        .unwrap(),
        (SampleTrimMode::DryRun, Some("codex/0.163.0".to_owned()))
    );
    for combined in [
        vec!["--check".to_owned(), "--dry-run".to_owned()],
        vec!["--dry-run".to_owned(), "--check".to_owned()],
    ] {
        let err = parse_sample_trim_args(dir.path(), &combined)
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            format!("cannot combine `--check` and `--dry-run`; {SAMPLE_TRIM_USAGE}"),
            "{combined:?}"
        );
    }
    for invalid in [
        vec!["--unknown".to_owned()],
        vec!["--check".to_owned(), "--check".to_owned()],
        vec!["--dry-run".to_owned(), "--dry-run".to_owned()],
        vec!["codex".to_owned(), "codex".to_owned()],
        vec!["../outside".to_owned()],
        vec!["codex/0.163.0/extra".to_owned()],
        vec!["nonexistent".to_owned()],
    ] {
        assert!(
            parse_sample_trim_args(dir.path(), &invalid).is_err(),
            "expected error for {invalid:?}"
        );
    }
}

#[test]
fn support_diff_args_resolve_corpus_versions_and_external_dirs() {
    let root = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    fs::create_dir_all(
        root.path()
            .join("crates/rimz/tests/samples/antigravity/1.5.25"),
    )
    .unwrap();
    fs::create_dir_all(
        root.path()
            .join("crates/rimz/tests/samples/antigravity/1.5.29"),
    )
    .unwrap();

    let rel_capture = cwd.path().join("captures/run1");
    fs::create_dir_all(&rel_capture).unwrap();
    let abs_capture = fs::canonicalize(&rel_capture)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    let as_vec = |items: &[&str]| {
        items
            .iter()
            .map(|item| (*item).to_owned())
            .collect::<Vec<_>>()
    };

    assert_eq!(
        parse_support_diff_args(
            root.path(),
            cwd.path(),
            &as_vec(&["antigravity", "--from", "1.5.25", "--to", "1.5.29"]),
        )
        .unwrap(),
        SupportDiffArgs {
            adapter: "antigravity".to_owned(),
            from: "1.5.25".to_owned(),
            to: SupportDiffTo::Version {
                version: "1.5.29".to_owned(),
            },
        }
    );
    assert_eq!(
        parse_support_diff_args(
            root.path(),
            cwd.path(),
            &as_vec(&["--from", "1.5.25", "--to", "1.5.25", "antigravity"]),
        )
        .unwrap(),
        SupportDiffArgs {
            adapter: "antigravity".to_owned(),
            from: "1.5.25".to_owned(),
            to: SupportDiffTo::Version {
                version: "1.5.25".to_owned(),
            },
        }
    );
    assert_eq!(
        parse_support_diff_args(
            root.path(),
            cwd.path(),
            &as_vec(&["antigravity", "--from", "1.5.25", "--to", "captures/run1"]),
        )
        .unwrap(),
        SupportDiffArgs {
            adapter: "antigravity".to_owned(),
            from: "1.5.25".to_owned(),
            to: SupportDiffTo::Dir {
                path: abs_capture.clone(),
            },
        }
    );
    assert_eq!(
        parse_support_diff_args(
            root.path(),
            cwd.path(),
            &as_vec(&[
                "antigravity",
                "--from",
                "1.5.25",
                "--to",
                abs_capture.as_str(),
            ]),
        )
        .unwrap(),
        SupportDiffArgs {
            adapter: "antigravity".to_owned(),
            from: "1.5.25".to_owned(),
            to: SupportDiffTo::Dir { path: abs_capture },
        }
    );

    let neither_err = parse_support_diff_args(
        root.path(),
        cwd.path(),
        &as_vec(&["antigravity", "--from", "1.5.25", "--to", "1.5.99"]),
    )
    .unwrap_err()
    .to_string();
    let missing_dir = std::path::absolute(cwd.path().join("1.5.99")).unwrap();
    assert_eq!(
        neither_err,
        format!(
            "invalid --to `1.5.99` for adapter `antigravity`: neither a checked-in corpus \
             version at crates/rimz/tests/samples/antigravity/1.5.99 nor an existing directory \
             at {}",
            missing_dir.display()
        )
    );

    let not_a_dir = cwd.path().join("plain-file");
    fs::write(&not_a_dir, "x").unwrap();
    let not_a_dir_err = parse_support_diff_args(
        root.path(),
        cwd.path(),
        &as_vec(&["antigravity", "--from", "1.5.25", "--to", "plain-file"]),
    )
    .unwrap_err()
    .to_string();
    let abs_plain = std::path::absolute(&not_a_dir).unwrap();
    assert_eq!(
        not_a_dir_err,
        format!(
            "invalid --to `plain-file` for adapter `antigravity`: not a checked-in corpus \
             version at crates/rimz/tests/samples/antigravity/plain-file, and {} is not a \
             directory",
            abs_plain.display()
        )
    );

    for (invalid, expected) in [
        (
            as_vec(&[]),
            format!("missing <adapter>; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&["antigravity"]),
            format!("missing `--from <version>`; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&["antigravity", "--from", "1.5.25"]),
            format!("missing `--to <version|dir>`; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&["antigravity", "--to", "1.5.29"]),
            format!("missing `--from <version>`; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&["--from", "1.5.25", "--to", "1.5.29"]),
            format!("missing <adapter>; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&["", "--from", "1.5.25", "--to", "1.5.29"]),
            format!("adapter cannot be empty; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&["antigravity", "extra", "--from", "1.5.25", "--to", "1.5.29"]),
            format!("unexpected extra argument `extra`; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&[
                "antigravity",
                "--from",
                "1.5.25",
                "--from",
                "1.5.29",
                "--to",
                "1.5.29",
            ]),
            format!("duplicate `--from`; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&[
                "antigravity",
                "--from",
                "1.5.25",
                "--to",
                "1.5.29",
                "--to",
                "1.5.25",
            ]),
            format!("duplicate `--to`; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&["antigravity", "--from=1.5.25", "--to", "1.5.29"]),
            format!("unknown flag `--from=1.5.25`; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&["antigravity", "--from", "1.5.25", "--to=1.5.29"]),
            format!("unknown flag `--to=1.5.29`; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&[
                "antigravity",
                "--from",
                "1.5.25",
                "--to",
                "1.5.29",
                "--bogus",
            ]),
            format!("unknown flag `--bogus`; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&["unknown", "--from", "1.5.25", "--to", "1.5.29"]),
            "unknown adapter `unknown`: no directory at crates/rimz/tests/samples/unknown"
                .to_owned(),
        ),
        (
            as_vec(&["../antigravity", "--from", "1.5.25", "--to", "1.5.29"]),
            "invalid adapter `../antigravity`; expected a directory name under \
             crates/rimz/tests/samples"
                .to_owned(),
        ),
        (
            as_vec(&["antigravity", "--from", "9.9.9", "--to", "1.5.29"]),
            "unknown --from version `9.9.9` for adapter `antigravity`: no directory at \
             crates/rimz/tests/samples/antigravity/9.9.9"
                .to_owned(),
        ),
        (
            as_vec(&["antigravity", "--from", "../1.5.25", "--to", "1.5.29"]),
            "invalid --from version `../1.5.25`; expected a checked-in version under \
             crates/rimz/tests/samples/antigravity"
                .to_owned(),
        ),
        (
            as_vec(&["antigravity", "--from"]),
            format!("`--from` requires a value; {SUPPORT_DIFF_USAGE}"),
        ),
        (
            as_vec(&["antigravity", "--from", "1.5.25", "--to"]),
            format!("`--to` requires a value; {SUPPORT_DIFF_USAGE}"),
        ),
    ] {
        let err = parse_support_diff_args(root.path(), cwd.path(), &invalid)
            .unwrap_err()
            .to_string();
        assert_eq!(err, expected, "unexpected error for {invalid:?}");
    }
}

#[test]
fn no_capture_is_recognized_in_both_spellings_and_after_the_separator() {
    assert!(requests_no_capture(&["--no-capture".to_owned()]));
    assert!(requests_no_capture(&[
        "--".to_owned(),
        "--nocapture".to_owned()
    ]));
    assert!(!requests_no_capture(&[
        "auth".to_owned(),
        "-P".to_owned(),
        "live".to_owned()
    ]));
}

#[test]
fn nextest_json_keeps_only_filterset_matches() {
    let output = r#"{
            "rust-suites": {
                "xtask::bin/xtask": {
                    "binary-path": "/target/debug/deps/xtask-0123",
                    "cwd": "/checkout/xtask",
                    "testcases": {
                        "tests::matched": {
                            "filter-match": {"status": "matches"}
                        },
                        "tests::other": {
                            "filter-match": {"status": "mismatch", "reason": "expression"}
                        }
                    }
                }
            }
        }"#;
    assert_eq!(
        parse_nextest_list(output).unwrap(),
        vec!["tests::matched".to_owned()]
    );
}

fn listing(suites: &[(&str, &[(&str, &str)])]) -> String {
    let suites: serde_json::Map<String, serde_json::Value> = suites
        .iter()
        .map(|(id, tests)| {
            let testcases: serde_json::Map<String, serde_json::Value> = tests
                .iter()
                .map(|(name, status)| {
                    (
                        (*name).to_owned(),
                        serde_json::json!({"filter-match": {"status": status}}),
                    )
                })
                .collect();
            (
                (*id).to_owned(),
                serde_json::json!({
                    "binary-path": format!("/target/debug/deps/{id}-0123"),
                    "cwd": format!("/checkout/{id}"),
                    "testcases": testcases,
                }),
            )
        })
        .collect();
    serde_json::json!({"rust-suites": suites}).to_string()
}

#[test]
fn one_listed_match_resolves_to_its_binary_and_cwd() {
    let output = listing(&[
        ("unit", &[("doctor::mixed", "mismatch")]),
        (
            "integration",
            &[("doctor::mixed", "matches"), ("doctor::other", "mismatch")],
        ),
    ]);

    let test = sole_listed_test(&output, "doctor::mixed").unwrap();

    assert_eq!(test.name, "doctor::mixed");
    assert_eq!(
        test.binary,
        Path::new("/target/debug/deps/integration-0123")
    );
    assert_eq!(test.cwd, Path::new("/checkout/integration"));
}

#[test]
fn zero_or_several_listed_matches_refuse_with_the_exact_name_fix() {
    let none = listing(&[("integration", &[("doctor::mixed", "mismatch")])]);
    let err = sole_listed_test(&none, "mixed").unwrap_err().to_string();
    assert!(err.contains("no test is named `mixed`"), "{err}");
    assert!(err.contains("cargo xtask test --list mixed"), "{err}");

    let several = listing(&[
        ("integration", &[("doctor::mixed", "matches")]),
        (
            "unit",
            &[("cli::mixed", "matches"), ("cli::other", "mismatch")],
        ),
    ]);
    let err = sole_listed_test(&several, "mixed").unwrap_err().to_string();
    assert!(err.contains("`mixed` names 2 tests"), "{err}");
    assert!(err.contains("\n  integration doctor::mixed"), "{err}");
    assert!(err.contains("\n  unit cli::mixed"), "{err}");
    assert!(!err.contains("cli::other"), "{err}");
    assert!(err.contains("cargo xtask test --list mixed"), "{err}");
}

#[test]
fn requested_names_match_whole_path_suffixes_only() {
    let matches = match_requested_names(
        &[
            "leaf".to_owned(),
            "nested::leaf".to_owned(),
            "missing".to_owned(),
        ],
        &["tests::leaf".to_owned(), "tests::nested::leaf".to_owned()],
    );
    assert_eq!(
        matches,
        RequestedMatches {
            matched_requests: 2,
            matched_tests: 2,
            unmatched: vec!["missing".to_owned()],
        }
    );
    assert!(!test_name_matches_request("tests::leaf_extra", "leaf"));
}

#[test]
fn nextest_archive_file_reads_split_and_equals_forms() {
    let split = [
        "--archive-file".to_owned(),
        "target/ci/archive.tar.zst".to_owned(),
    ];
    let equals = ["--archive-file=archive.tar.zst".to_owned()];

    assert_eq!(
        nextest_archive_file(&split).as_deref(),
        Some(Path::new("target/ci/archive.tar.zst"))
    );
    assert_eq!(
        nextest_archive_file(&equals).as_deref(),
        Some(Path::new("archive.tar.zst"))
    );
    assert_eq!(nextest_archive_file(&[]), None);
}

#[test]
fn nextest_command_drops_build_flags_only_for_an_archive() {
    let archive = ["--archive-file".to_owned(), "tests.tar.zst".to_owned()];
    let profile = ["--profile".to_owned(), "gate".to_owned()];

    assert_eq!(nextest_command("run", &archive), ["nextest", "run"]);
    assert_eq!(nextest_command("list", &profile), nextest_args("list"));
}

#[test]
fn behind_trunk_warning_repeats_beside_gate_completion_verdict() {
    assert_eq!(format_behind_trunk_warning(0), None);
    assert_eq!(
        format_behind_trunk_warning(1).as_deref(),
        Some("warning: branch is 1 commit behind origin/main; rebase first")
    );
    let seven = format_behind_trunk_warning(7).unwrap();
    assert_eq!(
        seven,
        "warning: branch is 7 commits behind origin/main; rebase first"
    );

    assert_eq!(format_gate_complete(&[], None, None), "gate: pass");
    assert_eq!(
        format_gate_complete(&["lint", "test"], None, None),
        "gate: fail (lint, test)"
    );
    assert_eq!(
        format_gate_complete(&[], Some(&seven), None),
        format!("{seven}\ngate: pass")
    );
    assert_eq!(
        format_gate_complete(&["test"], Some(&seven), None),
        format!("{seven}\ngate: fail (test)")
    );

    let hint = format_cross_check_hint(&BTreeSet::from(["src/proc.rs".to_owned()])).unwrap();
    assert_eq!(
        hint,
        "NEXT: cargo xtask cross-check (platform code changed in src/proc.rs)"
    );
    assert_eq!(format_cross_check_hint(&BTreeSet::new()), None);
    assert_eq!(
        format_gate_complete(&[], None, Some(&hint)),
        format!("gate: pass\n{hint}")
    );
    assert_eq!(
        format_gate_complete(&[], Some(&seven), Some(&hint)),
        format!("{seven}\ngate: pass\n{hint}")
    );
    assert_eq!(
        format_gate_complete(&["test"], Some(&seven), Some(&hint)),
        format!("{seven}\ngate: fail (test)\n{hint}")
    );

    let many: BTreeSet<String> = (1..=7).map(|i| format!("src/f{i}.rs")).collect();
    assert_eq!(
        format_cross_check_hint(&many).as_deref(),
        Some(
            "NEXT: cargo xtask cross-check (platform code changed in \
             src/f1.rs, src/f2.rs, src/f3.rs, src/f4.rs, src/f5.rs (+2 more))"
        )
    );
}

#[test]
fn require_cross_check_tools_fails_with_setup_pointer_for_each_missing_tool() {
    assert!(require_cross_check_tools(|_| true).is_ok());

    let missing_zig = require_cross_check_tools(|tool| tool != "zig")
        .unwrap_err()
        .to_string();
    assert!(missing_zig.contains("`zig` is missing"), "{missing_zig}");
    assert!(
        missing_zig.contains("docs/contributing/build-and-ci.md#release-packaging"),
        "{missing_zig}"
    );
    assert!(missing_zig.contains("NEXT:"), "{missing_zig}");

    let missing_zigbuild = require_cross_check_tools(|tool| tool != "cargo-zigbuild")
        .unwrap_err()
        .to_string();
    assert!(
        missing_zigbuild.contains("`cargo-zigbuild` is missing"),
        "{missing_zigbuild}"
    );
    assert!(
        missing_zigbuild.contains("docs/contributing/build-and-ci.md#release-packaging"),
        "{missing_zigbuild}"
    );

    let missing_both = require_cross_check_tools(|_| false)
        .unwrap_err()
        .to_string();
    assert!(
        missing_both.contains("`cargo-zigbuild` and `zig` are missing"),
        "{missing_both}"
    );
    assert!(
        missing_both.contains("docs/contributing/build-and-ci.md#release-packaging"),
        "{missing_both}"
    );
}

#[test]
fn cross_check_hint_inspects_uncommitted_and_untracked_rs_against_merge_base() {
    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args([
                "-c",
                "user.name=Cross Test",
                "-c",
                "user.email=cross@example.test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-b", "main"]);
    fs::create_dir_all(root.join("crates/rimz/src")).unwrap();
    fs::create_dir_all(root.join("crates/rimz/docs")).unwrap();
    fs::create_dir_all(root.join("xtask/src")).unwrap();
    fs::write(root.join(".gitignore"), "target/\n").unwrap();
    fs::write(
        root.join("crates/rimz/src/context_only.rs"),
        "#[cfg(target_os = \"linux\")]\npub fn old() {}\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/rimz/src/target_os.rs"),
        "pub fn old() {}\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/rimz/src/removed_line.rs"),
        "#[cfg(target_os = \"linux\")]\npub fn kept() {}\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/rimz/src/deleted_file.rs"),
        "use libc::kill;\n",
    )
    .unwrap();
    git(root, &["add", ".gitignore", "crates"]);
    git(root, &["commit", "-m", "base"]);
    git(root, &["branch", "feature"]);

    // Advance origin/main with a platform-gated file that the branch does not touch.
    fs::write(
        root.join("crates/rimz/src/trunk_only.rs"),
        "#[cfg(target_os = \"macos\")]\npub fn darwin() {}\n",
    )
    .unwrap();
    git(root, &["add", "crates/rimz/src/trunk_only.rs"]);
    git(root, &["commit", "-m", "trunk platform commit"]);
    git(root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);

    git(root, &["checkout", "feature"]);
    assert_eq!(cross_check_hint(root), None);

    // One file per trigger-table case: matching and non-matching tracked edits
    // (committed, staged, unstaged, intent-to-add, removed line, deleted file)
    // alongside matching and non-matching untracked, xtask, and gitignored files.
    let matching_committed = [
        (
            "crates/rimz/src/match_cfg_target_os.rs",
            "#[cfg(target_os = \"linux\")]\npub fn f() {}\n",
        ),
        (
            "crates/rimz/src/match_cfg_not_target_os.rs",
            "#[cfg(not(target_os = \"macos\"))]\npub fn f() {}\n",
        ),
        (
            "crates/rimz/src/match_cfg_attr.rs",
            "#[cfg_attr(not(target_os = \"linux\"), allow(dead_code))]\npub fn f() {}\n",
        ),
        (
            "crates/rimz/src/match_cfg_macro.rs",
            "pub fn f() -> bool { cfg!(target_os = \"macos\") }\n",
        ),
        (
            "crates/rimz/src/match_target_arch.rs",
            "pub fn f() -> bool { cfg!(target_arch = \"aarch64\") }\n",
        ),
        (
            "crates/rimz/src/match_target_env.rs",
            "#[cfg(target_env = \"musl\")]\npub fn f() {}\n",
        ),
        (
            "crates/rimz/src/match_target_vendor.rs",
            "#[cfg(target_vendor = \"apple\")]\npub fn f() {}\n",
        ),
        (
            "crates/rimz/src/match_target_pointer_width.rs",
            "#[cfg(target_pointer_width = \"64\")]\npub fn f() {}\n",
        ),
        ("crates/rimz/src/match_nix.rs", "use nix::unistd::Pid;\n"),
        (
            "crates/rimz/src/match_unix_and_nix.rs",
            "pub fn f() { let _ = (std::os::unix::fs::PermissionsExt::mode, nix::unistd::Pid::this()); }\n",
        ),
    ];
    let non_matching_committed = [
        (
            "crates/rimz/src/skip_std_os_unix.rs",
            "use std::os::unix::process::ExitStatusExt;\n",
        ),
        (
            "crates/rimz/src/skip_cfg_unix.rs",
            "#[cfg(unix)]\npub fn f() {}\n",
        ),
        (
            "crates/rimz/src/skip_cfg_windows.rs",
            "#[cfg(windows)]\npub fn f() {}\n",
        ),
        (
            "crates/rimz/src/skip_target_family.rs",
            "#[cfg(target_family = \"unix\")]\npub fn f() {}\n",
        ),
        (
            "crates/rimz/src/skip_target_os_name.rs",
            "let target_os_name = 1;\n",
        ),
        (
            "crates/rimz/src/skip_my_target_os.rs",
            "let my_target_os = 1;\n",
        ),
        ("crates/rimz/src/skip_my_libc.rs", "use my_libc::foo;\n"),
        (
            "crates/rimz/docs/notes.md",
            "#[cfg(target_os = \"linux\")]\n",
        ),
        (
            "xtask/src/gates.rs",
            "#[cfg(target_os = \"linux\")]\npub fn outside_rimz() {}\n",
        ),
    ];
    for (path, body) in matching_committed
        .iter()
        .chain(non_matching_committed.iter())
    {
        fs::write(root.join(path), body).unwrap();
    }
    git(root, &["add", "crates", "xtask"]);
    git(root, &["commit", "-m", "branch cases"]);

    // Staged, unstaged (including context-only, filename-only, removed line,
    // deleted file), and intent-to-add edits.
    fs::write(
        root.join("crates/rimz/src/match_libc.rs"),
        "pub type P = libc::pid_t;\n",
    )
    .unwrap();
    git(root, &["add", "crates/rimz/src/match_libc.rs"]);
    fs::write(
        root.join("crates/rimz/src/context_only.rs"),
        "#[cfg(target_os = \"linux\")]\npub fn new() {}\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/rimz/src/target_os.rs"),
        "pub fn new() {}\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/rimz/src/removed_line.rs"),
        "pub fn kept() {}\n",
    )
    .unwrap();
    fs::remove_file(root.join("crates/rimz/src/deleted_file.rs")).unwrap();
    fs::write(
        root.join("crates/rimz/src/match_rustix.rs"),
        "pub fn pid() { let _ = rustix::process::getpid(); }\n",
    )
    .unwrap();
    git(root, &["add", "-N", "crates/rimz/src/match_rustix.rs"]);

    // Untracked matching, non-matching, out-of-crate, non-.rs, and gitignored files.
    fs::write(
        root.join("crates/rimz/src/untracked_rustix.rs"),
        "pub fn pid() { let _ = rustix::process::getpid(); }\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/rimz/src/untracked_target_env.rs"),
        "target_env\n",
    )
    .unwrap();
    fs::write(
        root.join("crates/rimz/src/untracked_plain.rs"),
        "use std::os::unix::fs::PermissionsExt;\n",
    )
    .unwrap();
    fs::write(
        root.join("xtask/src/untracked.rs"),
        "#[cfg(target_os = \"linux\")]\npub fn x() {}\n",
    )
    .unwrap();
    fs::write(root.join("crates/rimz/notes.md"), "target_os = \"macos\"\n").unwrap();
    fs::create_dir_all(root.join("crates/rimz/target")).unwrap();
    fs::write(
        root.join("crates/rimz/target/gen.rs"),
        "use nix::unistd::Pid;\n",
    )
    .unwrap();

    // `submodule.recurse=true` must not break `git grep --untracked`.
    git(root, &["config", "submodule.recurse", "true"]);

    let expected_tracked: BTreeSet<String> = matching_committed
        .iter()
        .map(|(path, _)| (*path).to_owned())
        .chain([
            "crates/rimz/src/deleted_file.rs".to_owned(),
            "crates/rimz/src/match_libc.rs".to_owned(),
            "crates/rimz/src/match_rustix.rs".to_owned(),
            "crates/rimz/src/removed_line.rs".to_owned(),
        ])
        .collect();
    let mut expected_all = expected_tracked.clone();
    expected_all.insert("crates/rimz/src/untracked_rustix.rs".to_owned());
    expected_all.insert("crates/rimz/src/untracked_target_env.rs".to_owned());
    assert_eq!(cross_check_trigger_files(root), Some(expected_all));

    // When untracked .rs files exist and none match (`git grep` exits 1),
    // tracked matches still trigger.
    fs::remove_file(root.join("crates/rimz/src/untracked_rustix.rs")).unwrap();
    fs::remove_file(root.join("crates/rimz/src/untracked_target_env.rs")).unwrap();
    assert_eq!(cross_check_trigger_files(root), Some(expected_tracked));

    // Resetting branch changes leaves only non-matching untracked files (no hint),
    // and adding one matching untracked .rs file triggers on it alone.
    git(root, &["reset", "--hard", "HEAD~1"]);
    assert_eq!(cross_check_trigger_files(root), Some(BTreeSet::new()));
    assert_eq!(cross_check_hint(root), None);
    fs::write(
        root.join("crates/rimz/src/untracked_rustix.rs"),
        "pub fn pid() { let _ = rustix::process::getpid(); }\n",
    )
    .unwrap();
    assert_eq!(
        cross_check_hint(root).as_deref(),
        Some(
            "NEXT: cargo xtask cross-check (platform code changed in crates/rimz/src/untracked_rustix.rs)"
        )
    );

    // Missing origin/main and non-git directories fail silent.
    let no_origin = tempfile::tempdir().unwrap();
    git(no_origin.path(), &["init"]);
    fs::create_dir_all(no_origin.path().join("crates/rimz/src")).unwrap();
    fs::write(
        no_origin.path().join("crates/rimz/src/lib.rs"),
        "#[cfg(target_os = \"linux\")]\nfn x() {}\n",
    )
    .unwrap();
    assert_eq!(cross_check_hint(no_origin.path()), None);

    let not_a_repo = tempfile::tempdir().unwrap();
    assert_eq!(cross_check_hint(not_a_repo.path()), None);
}
