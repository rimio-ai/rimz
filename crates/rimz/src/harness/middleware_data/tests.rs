use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use serde_json::json;

use super::refresh::{Outcome, run_in};
use super::*;

fn source(command: &[&str]) -> MiddlewareDataSource {
    MiddlewareDataSource {
        command: command.iter().map(|arg| (*arg).to_owned()).collect(),
        every: Duration::from_secs(300),
        timeout: Duration::from_secs(5),
    }
}

fn sh(script: &str) -> MiddlewareDataSource {
    source(&["sh", "-c", script])
}

fn sh_with(script: &str, args: &[&Path]) -> MiddlewareDataSource {
    let mut source = sh(script);
    source.command.push("sh".to_owned());
    source
        .command
        .extend(args.iter().map(|arg| arg.to_string_lossy().into_owned()));
    source
}

#[track_caller]
fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

#[track_caller]
fn seed(dir: &Path, name: &str, record: &Record) {
    crate::disk::atomic::write_temp_then_rename_cache(&record_path(dir, name), record).unwrap();
}

fn good_record(source: &MiddlewareDataSource, at: Timestamp) -> Record {
    Record {
        v: RECORD_VERSION,
        command: source.command.clone(),
        value: json!({"n": 1}),
        read_at: Some(at),
        last_attempt_at: at,
        error: None,
    }
}

fn unread(error: &str) -> DataRead {
    DataRead {
        value: None,
        read_at: None,
        age_ms: None,
        last_attempt_at: None,
        error: Some(error.to_owned()),
    }
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[track_caller]
fn runs(path: &Path) -> usize {
    std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

#[test]
fn read_tells_missing_changed_unreadable_failed_and_fresh_records_apart_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let probe = source(&["probe", "--json"]);
    let now = at("2026-12-17T12:00:00Z");
    let earlier = at("2026-12-17T11:58:30Z");
    let failed_at = at("2026-12-17T11:59:00Z");
    seed(dir.path(), "fresh", &good_record(&probe, earlier));
    seed(
        dir.path(),
        "changed",
        &good_record(&source(&["probe"]), earlier),
    );
    seed(
        dir.path(),
        "failed",
        &Record {
            last_attempt_at: failed_at,
            error: Some("exited with status 3".to_owned()),
            ..good_record(&probe, earlier)
        },
    );
    seed(
        dir.path(),
        "never-good",
        &Record {
            value: Value::Null,
            read_at: None,
            error: Some("timed out after 5s".to_owned()),
            ..good_record(&probe, earlier)
        },
    );
    seed(
        dir.path(),
        "future",
        &Record {
            v: 2,
            ..good_record(&probe, earlier)
        },
    );
    std::fs::write(record_path(dir.path(), "garbled"), "{not json").unwrap();
    let before = entries(dir.path());

    let reads: Vec<_> = [
        "absent",
        "changed",
        "fresh",
        "failed",
        "never-good",
        "future",
        "garbled",
    ]
    .into_iter()
    .map(|name| (name, read_in(dir.path(), name, &probe, now)))
    .collect();

    assert_eq!(
        reads,
        vec![
            ("absent", unread("not refreshed yet")),
            ("changed", unread("command changed since the last refresh")),
            (
                "fresh",
                DataRead {
                    value: Some(json!({"n": 1})),
                    read_at: Some(earlier),
                    age_ms: Some(90_000),
                    last_attempt_at: Some(earlier),
                    error: None,
                }
            ),
            (
                "failed",
                DataRead {
                    value: Some(json!({"n": 1})),
                    read_at: Some(earlier),
                    age_ms: Some(90_000),
                    last_attempt_at: Some(failed_at),
                    error: Some("exited with status 3".to_owned()),
                }
            ),
            (
                "never-good",
                DataRead {
                    value: None,
                    read_at: None,
                    age_ms: None,
                    last_attempt_at: Some(earlier),
                    error: Some("timed out after 5s".to_owned()),
                }
            ),
            (
                "future",
                unread("cache unreadable: unknown record version 2")
            ),
            (
                "garbled",
                unread("cache unreadable: key must be a string at line 1 column 2")
            ),
        ]
    );
    assert_eq!(
        entries(dir.path()),
        before,
        "reads leave the cache untouched"
    );
}

#[test]
fn due_when_never_attempted_after_every_elapses_or_when_the_attempt_is_in_the_future() {
    let probe = source(&["probe"]);
    let attempt = at("2026-12-17T12:00:00Z");
    let due: Vec<_> = [
        (None, "2026-12-17T12:00:00Z"),
        (Some(attempt), "2026-12-17T12:04:59Z"),
        (Some(attempt), "2026-12-17T12:05:00Z"),
        (Some(attempt), "2026-12-17T11:59:00Z"),
    ]
    .into_iter()
    .map(|(last_attempt_at, now)| {
        DataRead {
            last_attempt_at,
            ..unread("")
        }
        .is_due(&probe, at(now))
    })
    .collect();
    assert_eq!(due, vec![true, false, true, true]);
}

#[test]
fn refresh_records_the_value_and_read_time_and_runs_in_the_home_directory() {
    let dir = tempfile::tempdir().unwrap();
    let probe = sh(r#"printf '{"cwd":"%s"}' "$(pwd -P)""#);
    let before = Timestamp::now();

    let outcome = run_in(dir.path(), "probe", &probe, false).unwrap();

    let read = read_in(dir.path(), "probe", &probe, Timestamp::now());
    let home = std::fs::canonicalize(crate::utils::env::var_os("HOME").unwrap()).unwrap();
    assert_eq!(
        (
            outcome,
            read.value,
            read.error,
            read.read_at <= read.last_attempt_at,
            read.read_at.is_some_and(|read_at| read_at >= before),
        ),
        (
            Outcome::Refreshed,
            Some(json!({"cwd": home.to_string_lossy()})),
            None,
            true,
            true,
        )
    );
}

#[test]
fn failures_keep_the_last_good_value_and_record_one_error_line() {
    let long_ago = at("2026-01-01T00:00:00Z");
    let stderr_prefix = "exited with status 1; stderr: ";
    let long_stderr = format!(
        "{stderr_prefix}{} END",
        "e".repeat(1024 - stderr_prefix.len() - 4)
    );
    let cases = [
        (
            "non-zero exit",
            sh("echo first >&2; echo boom >&2; exit 3"),
            "exited with status 3; stderr: first boom".to_owned(),
        ),
        (
            "invalid json",
            sh("printf 'not json'"),
            "output is not one JSON value: expected ident at line 1 column 2".to_owned(),
        ),
        (
            "two values",
            sh("printf '1 2'"),
            "output is not one JSON value: trailing characters at line 1 column 3".to_owned(),
        ),
        (
            "timeout",
            MiddlewareDataSource {
                timeout: Duration::from_secs(1),
                ..sh("echo slow >&2; exec sleep 30")
            },
            "timed out after 1s; stderr: slow".to_owned(),
        ),
        ("over cap", sh("yes"), "output exceeded 256 KiB".to_owned()),
        (
            "spawn error",
            source(&["rimz-no-such-probe"]),
            "could not run `rimz-no-such-probe`: No such file or directory (os error 2)".to_owned(),
        ),
        (
            "signal",
            sh("kill -TERM $$"),
            "killed by signal: 15 (SIGTERM)".to_owned(),
        ),
        (
            "control characters",
            sh(r"printf '\033[31mred\033[0m\a' >&2; exit 2"),
            r"exited with status 2; stderr: \u{1b}[31mred\u{1b}[0m\u{7}".to_owned(),
        ),
        (
            "long stderr",
            sh("head -c 5000 /dev/zero | tr '\\0' e >&2; echo >&2; echo END >&2; exit 1"),
            long_stderr,
        ),
    ];
    let mut results = Vec::new();
    let mut expected = Vec::new();
    for (case, probe, error) in cases {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "probe", &good_record(&probe, long_ago));
        let outcome = run_in(dir.path(), "probe", &probe, false).unwrap();
        let read = read_in(dir.path(), "probe", &probe, Timestamp::now());
        results.push((
            case,
            outcome,
            read.value,
            read.read_at,
            read.last_attempt_at.is_some_and(|last| last > long_ago),
            read.error,
        ));
        expected.push((
            case,
            Outcome::Failed {
                error: error.clone(),
            },
            Some(json!({"n": 1})),
            Some(long_ago),
            true,
            Some(error),
        ));
    }
    assert_eq!(results, expected);
}

#[test]
fn timeout_and_over_cap_kill_the_whole_process_group() {
    let mut survivors = Vec::new();
    for (case, script) in [
        ("timeout", r#"(sleep 1; touch "$1") & exec sleep 30"#),
        ("over cap", r#"(sleep 1; touch "$1") & yes"#),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("survivor");
        let probe = MiddlewareDataSource {
            timeout: Duration::from_millis(200),
            ..sh_with(script, &[&mark])
        };
        let outcome = run_in(dir.path(), "probe", &probe, false).unwrap();
        thread::sleep(Duration::from_millis(1500));
        survivors.push((
            case,
            matches!(outcome, Outcome::Failed { .. }),
            mark.exists(),
        ));
    }
    assert_eq!(
        survivors,
        vec![("timeout", true, false), ("over cap", true, false)]
    );
}

#[test]
fn a_changed_command_reads_as_never_refreshed_and_is_due() {
    let dir = tempfile::tempdir().unwrap();
    let old = sh("printf 1");
    let new = sh("printf 2");
    let now = Timestamp::now();
    seed(dir.path(), "probe", &good_record(&old, now));

    let read = read_in(dir.path(), "probe", &new, now);
    let outcome = run_in(dir.path(), "probe", &new, false).unwrap();

    assert_eq!(
        (
            read.error.as_deref(),
            read.is_due(&new, now),
            outcome,
            read_in(dir.path(), "probe", &new, Timestamp::now()).value,
        ),
        (
            Some("command changed since the last refresh"),
            true,
            Outcome::Refreshed,
            Some(json!(2)),
        )
    );
}

#[test]
fn a_fresh_source_is_not_due_until_every_elapses_and_force_runs_it_anyway() {
    let dir = tempfile::tempdir().unwrap();
    let count = dir.path().join("count");
    let probe = sh_with(r#"echo run >> "$1"; printf 1"#, &[&count]);

    let first = run_in(dir.path(), "probe", &probe, false).unwrap();
    let last_attempt = read_in(dir.path(), "probe", &probe, Timestamp::now())
        .last_attempt_at
        .unwrap();
    let second = run_in(dir.path(), "probe", &probe, false).unwrap();
    let forced = run_in(dir.path(), "probe", &probe, true).unwrap();

    let next_due = last_attempt + SignedDuration::from_secs(300);
    assert_eq!(
        (
            first,
            matches!(second, Outcome::NotDue { age_ms: Some(_), next_due: due } if due == next_due),
            forced,
            runs(&count),
        ),
        (Outcome::Refreshed, true, Outcome::Refreshed, 2),
        "second: {second:?}"
    );
}

#[test]
fn a_second_refresher_skips_a_source_whose_refresh_is_in_progress() {
    let dir = tempfile::tempdir().unwrap();
    let count = dir.path().join("count");
    let started = dir.path().join("started");
    let probe = sh_with(
        r#"echo run >> "$1"; touch "$2"; sleep 1; printf 1"#,
        &[&count, &started],
    );

    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(|| run_in(dir.path(), "probe", &probe, false).unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !started.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let second = run_in(dir.path(), "probe", &probe, false).unwrap();
        (first.join().unwrap(), second)
    });
    let third = run_in(dir.path(), "probe", &probe, false).unwrap();

    assert_eq!(
        (
            first,
            second,
            matches!(third, Outcome::NotDue { .. }),
            runs(&count)
        ),
        (Outcome::Refreshed, Outcome::Busy, true, 1),
        "third: {third:?}"
    );
}

#[test]
fn host_trigger_spawns_only_for_due_sources_and_at_most_once_per_check_interval() {
    let dir = tempfile::tempdir().unwrap();
    let probe = sh("printf 1");
    let none = BTreeMap::new();
    let one = BTreeMap::from([("probe".to_owned(), probe.clone())]);
    let start = at("2026-12-17T12:00:00Z");
    let secs = |seconds: i64| start + SignedDuration::from_secs(seconds);
    let mut memo = RefreshMemo::default();
    let spawns = Cell::new(0);
    let mut step =
        |sources: &BTreeMap<String, MiddlewareDataSource>, now: Timestamp, fail: bool| {
            spawn_if_due(dir.path(), sources, now, &mut memo, || {
                spawns.set(spawns.get() + 1);
                if fail {
                    Err(std::io::Error::other("spawn refused"))
                } else {
                    Ok(())
                }
            });
            (spawns.get(), memo.last_check)
        };

    let mut seen = vec![
        ("no sources", step(&none, secs(0), false)),
        ("never refreshed", step(&one, secs(0), false)),
        ("inside the interval", step(&one, secs(5), false)),
        ("failed spawn", step(&one, secs(10), true)),
        ("after a failed spawn", step(&one, secs(15), false)),
    ];
    seed(dir.path(), "probe", &good_record(&probe, secs(20)));
    seen.push(("fresh", step(&one, secs(20), false)));
    seen.push(("due again", step(&one, secs(320), false)));

    assert_eq!(
        seen,
        vec![
            ("no sources", (0, None)),
            ("never refreshed", (1, Some(secs(0)))),
            ("inside the interval", (1, Some(secs(0)))),
            ("failed spawn", (2, Some(secs(10)))),
            ("after a failed spawn", (2, Some(secs(10)))),
            ("fresh", (2, Some(secs(20)))),
            ("due again", (3, Some(secs(320)))),
        ]
    );
}

#[test]
fn the_source_command_runs_without_the_room_pin() {
    let dir = tempfile::tempdir().unwrap();
    let probe =
        sh(r#"printf '["%s","%s"]' "${RIMZ_WORKSPACE_ID-unset}" "${RIMZ_PROJECT_ROOT-unset}""#);
    let frame = BTreeMap::from([
        ("HOME".to_owned(), dir.path().display().to_string()),
        (
            "PATH".to_owned(),
            crate::utils::env::var("PATH").unwrap_or_default(),
        ),
        (
            crate::workspace::ENV_WORKSPACE_ID.to_owned(),
            "ws_pinned".to_owned(),
        ),
        (
            crate::workspace::ENV_PROJECT_ROOT.to_owned(),
            dir.path().display().to_string(),
        ),
    ]);

    let outcome = crate::utils::env::with_frame(frame, dir.path().to_path_buf(), || {
        run_in(dir.path(), "probe", &probe, false).unwrap()
    });

    assert_eq!(
        (
            outcome,
            read_in(dir.path(), "probe", &probe, Timestamp::now()).value
        ),
        (Outcome::Refreshed, Some(json!(["unset", "unset"])))
    );
}

#[test]
fn the_attempt_stamp_is_the_end_of_the_run_so_a_slow_source_is_not_due_when_it_ends() {
    let mut seen = Vec::new();
    for (case, script) in [
        ("refreshed", "sleep 1; printf 1"),
        ("failed", "sleep 1; exit 1"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let probe = MiddlewareDataSource {
            every: Duration::from_secs(1),
            ..sh(script)
        };
        let one_second_in = Timestamp::now() + SignedDuration::from_secs(1);
        let outcome = run_in(dir.path(), "probe", &probe, false).unwrap();
        let ended = Timestamp::now();
        let read = read_in(dir.path(), "probe", &probe, ended);
        seen.push((
            case,
            outcome == Outcome::Refreshed,
            read.read_at.is_some_and(|read_at| read_at < one_second_in),
            read.last_attempt_at
                .is_some_and(|last| last >= one_second_in),
            read.is_due(&probe, ended),
        ));
    }
    assert_eq!(
        seen,
        vec![
            ("refreshed", true, true, true, false),
            ("failed", false, false, true, false),
        ]
    );
}

#[test]
fn a_tick_start_runs_once_when_any_source_is_due_and_never_when_none_is() {
    let dir = tempfile::tempdir().unwrap();
    let now = at("2026-12-17T12:00:00Z");
    let fresh = sh("printf 1");
    let stale = sh("printf 2");
    seed(dir.path(), "fresh", &good_record(&fresh, now));
    let declared = |rows: &[(&str, &MiddlewareDataSource)]| {
        rows.iter()
            .map(|(name, source)| ((*name).to_owned(), (*source).clone()))
            .collect::<BTreeMap<_, _>>()
    };
    let mut seen = Vec::new();
    for (case, sources, fail) in [
        ("none declared", declared(&[]), false),
        ("none due", declared(&[("fresh", &fresh)]), false),
        (
            "two due",
            declared(&[("fresh", &fresh), ("a", &stale), ("b", &stale)]),
            false,
        ),
        ("failed start", declared(&[("a", &stale)]), true),
    ] {
        let starts = Cell::new(0);
        let result = start_if_due(dir.path(), &sources, now, || {
            starts.set(starts.get() + 1);
            if fail {
                Err(std::io::Error::other("start refused"))
            } else {
                Ok(())
            }
        });
        seen.push((
            case,
            starts.get(),
            result.map_err(|error| error.to_string()),
        ));
    }
    assert_eq!(
        seen,
        vec![
            ("none declared", 0, Ok(())),
            ("none due", 0, Ok(())),
            ("two due", 1, Ok(())),
            ("failed start", 1, Err("start refused".to_owned())),
        ]
    );
}
