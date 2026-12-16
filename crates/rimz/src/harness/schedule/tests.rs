use super::*;
use crate::config::{LaunchKind, WatchSpec};
use jiff::SignedDuration;
use jiff::civil::date;

#[test]
fn delivery_owners_follow_provenance_and_precedence() {
    let meta = crate::config::WaitMeta {
        armed_at: Timestamp::UNIX_EPOCH,
        delay: Some("5m".into()),
        reader: Some("planner".into()),
        joined_until: None,
    };
    for (team, resident, self_wait, expected) in [
        (None, None, true, "self"),
        (None, None, false, "loop:deployment"),
        (None, Some("sweep"), false, "loop:sweep"),
        (Some("forge#lane"), None, false, "team:forge#lane"),
        (None, Some("sweep"), true, "loop:sweep"),
        (Some("forge#lane"), Some("sweep"), true, "team:forge#lane"),
    ] {
        let entry = TaskEntry {
            wait: Some(wait_target()),
            team: team.map(|team| team.parse().unwrap()),
            loop_task: resident.map(str::to_owned),
            wait_meta: self_wait.then(|| meta.clone()),
            ..TaskEntry::default()
        };
        let task = catalog::LoadedTask::new("deployment", entry, catalog::TaskSource::Instance);
        assert_eq!(
            delivery_owner("deployment", task.entry()).to_string(),
            expected
        );
    }
}

#[test]
fn lost_watch_uses_host_grace_and_live_lock() {
    let dir = tempfile::tempdir().unwrap();
    let paths = crate::disk::paths::StatePaths::for_project_root_under(
        dir.path(),
        &dir.path().join("home"),
    )
    .unwrap();
    let armed_at = Timestamp::UNIX_EPOCH;
    let mut entry = TaskEntry {
        root: dir.path().to_path_buf(),
        watch: Some(WatchSpec::Command("false".into())),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at,
            delay: None,
            reader: Some("planner".into()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    };
    for (seconds, live, lost) in [
        (0, false, false),
        (30, false, false),
        (31, false, true),
        (60, true, false),
    ] {
        let now = armed_at + SignedDuration::from_secs(seconds);
        assert_eq!(
            watch_lost(Some(&paths), "shell-grace", &entry, live, now),
            lost,
            "{seconds}s live={live}"
        );
    }
    let within_grace = armed_at + SignedDuration::from_secs(5);
    let past_grace = armed_at + SignedDuration::from_secs(60);
    let output = signal::wait_output_path(&paths, "shell-grace", &entry);
    for verdict in [
        crate::harness::signal::WatchVerdict::Exited {
            code: Some(3),
            elapsed_ms: 400,
        },
        crate::harness::signal::WatchVerdict::TimedOut { elapsed_ms: 1_000 },
    ] {
        signal::publish_wait_verdict(&output, armed_at, &verdict).unwrap();
        assert_eq!(
            watch_liveness(Some(&paths), "shell-grace", &entry, false, within_grace),
            WatchLiveness::Watching
        );
        assert!(
            !watch_lost(Some(&paths), "shell-grace", &entry, false, past_grace),
            "recorded terminal verdict suppresses watch_lost: {verdict:?}"
        );
    }
    // A sidecar recorded for an earlier arming does not suppress Starting/Lost.
    signal::publish_wait_verdict(
        &output,
        armed_at - SignedDuration::from_secs(10),
        &crate::harness::signal::WatchVerdict::Exited {
            code: Some(0),
            elapsed_ms: 100,
        },
    )
    .unwrap();
    assert_eq!(
        watch_liveness(Some(&paths), "shell-grace", &entry, false, within_grace),
        WatchLiveness::Starting
    );
    assert!(watch_lost(
        Some(&paths),
        "shell-grace",
        &entry,
        false,
        past_grace
    ));
    signal::publish_wait_verdict(
        &output,
        armed_at,
        &crate::harness::signal::WatchVerdict::Running { elapsed_ms: 100 },
    )
    .unwrap();
    assert!(watch_lost(
        Some(&paths),
        "shell-grace",
        &entry,
        false,
        past_grace
    ));
    std::fs::write(signal::wait_verdict_path(&output), b"corrupt").unwrap();
    assert!(watch_lost(
        Some(&paths),
        "shell-grace",
        &entry,
        false,
        past_grace
    ));
    signal::clear_wait_verdict(&output).unwrap();

    entry.wait_meta = None;
    assert!(watch_lost(
        Some(&paths),
        "shell-grace",
        &entry,
        false,
        armed_at
    ));
    entry.watch = None;
    assert!(!watch_lost(
        Some(&paths),
        "shell-grace",
        &entry,
        false,
        armed_at
    ));
}

#[test]
fn lifecycle_kind_follows_the_stored_row() {
    let recurring = TaskEntry {
        cron: Some("*/5 * * * *".into()),
        ..spawn_entry()
    };
    let signal = TaskEntry {
        cron: None,
        signal: Some("ci.passed".into()),
        ..recurring.clone()
    };
    let cases = [
        (recurring.clone(), TaskKind::Routine),
        (
            TaskEntry {
                deadline: Some(Timestamp::UNIX_EPOCH),
                ..recurring.clone()
            },
            TaskKind::Routine,
        ),
        (signal.clone(), TaskKind::OneOff),
        (
            TaskEntry {
                repeat: true,
                ..signal.clone()
            },
            TaskKind::Routine,
        ),
        (
            TaskEntry {
                fire_at: Some(Timestamp::UNIX_EPOCH),
                ..spawn_entry()
            },
            TaskKind::OneOff,
        ),
        (
            TaskEntry {
                repeat: true,
                each_worktree: true,
                ..signal.clone()
            },
            TaskKind::Routine,
        ),
        (
            TaskEntry {
                watch: Some(WatchSpec::Command("true".into())),
                ..spawn_entry()
            },
            TaskKind::OneOff,
        ),
        (
            TaskEntry {
                loop_task: Some("owner".into()),
                ..signal.clone()
            },
            TaskKind::WakeUp,
        ),
        (
            TaskEntry {
                team: Some("forge#work".parse().unwrap()),
                ..signal.clone()
            },
            TaskKind::WakeUp,
        ),
    ];
    for (entry, expected) in cases {
        let task = catalog::LoadedTask::new("task", entry.clone(), catalog::TaskSource::Config);
        assert_eq!(task.kind(), expected, "{entry:?}");
    }
    let entry = TaskEntry {
        wait: Some(wait_target()),
        watch: Some(WatchSpec::Command("true".into())),
        ..spawn_entry()
    };
    assert_eq!(
        catalog::LoadedTask::new("wait", entry, catalog::TaskSource::Config).kind(),
        TaskKind::WakeUp
    );
}

#[test]
fn condition_count_projects_the_stored_timing_without_reading_again() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    for (expression, readings, unread, expected) in [
        (
            "pr=merged && !ci=failed && ci!=passed",
            vec![("pr", None), ("ci", Some("pending"))],
            vec![],
            Some((2, 3, 1)),
        ),
        (
            "pr=merged && !!ci=passed",
            vec![("pr", Some("merged")), ("ci", Some("passed"))],
            vec![],
            Some((2, 2, 0)),
        ),
        // A stale probe reads `None`, so the leaf is not read under negation too.
        ("ci=none", vec![("ci", None)], vec!["ci"], Some((0, 1, 1))),
        (
            "!ci=failed",
            vec![("ci", None)],
            vec!["ci"],
            Some((0, 1, 1)),
        ),
        ("pr=merged || ci=passed", vec![], vec![], None),
        ("!(pr=merged && ci=passed)", vec![], vec![], None),
    ] {
        let entry = TaskEntry {
            when: Some(vec![expression.into()]),
            ..spawn_entry()
        };
        let parsed = parse_trigger("test", &entry);
        let Trigger::Condition { expr, .. } = &parsed.as_ref().unwrap().trigger else {
            panic!("condition")
        };
        let readings: std::collections::BTreeMap<String, Option<String>> = readings
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.map(str::to_owned)))
            .collect();
        let verdict = when::Verdict {
            truth: expr.truth(&readings),
            readings,
            unread: unread
                .into_iter()
                .map(|key| {
                    (
                        key.to_owned(),
                        "probed before the last fire or first sight".to_owned(),
                    )
                })
                .collect(),
        };
        let timing = TaskTiming::evaluate(
            &parsed,
            catalog::TaskSource::Config,
            None,
            Some(now.timestamp()),
            None,
            &now,
        )
        .with_condition(&verdict, None, now.timestamp());
        let count = timing.condition_count();
        assert_eq!(
            count.map(|count| (count.met, count.total, count.not_read)),
            expected,
            "{expression}"
        );
        if let Some(count) = count {
            assert_eq!(count.met == count.total, verdict.truth == Some(true));
        }
    }
}

#[test]
fn condition_count_is_absent_without_an_observed_verdict() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let entry = TaskEntry {
        when: Some(vec!["ci=passed".into()]),
        ..spawn_entry()
    };
    let parsed = parse_trigger("test", &entry);
    for state in [
        TaskTimingState::Disabled(arming::DisabledReason::Manual),
        TaskTimingState::Unarmed,
        TaskTimingState::Paused(now.timestamp()),
        TaskTimingState::NoOccurrence,
    ] {
        let mut timing =
            TaskTiming::evaluate(&parsed, catalog::TaskSource::Config, None, None, None, &now);
        timing.state = state;
        assert_eq!(timing.condition_count(), None, "{:?}", timing.state());
    }
}

#[test]
fn true_condition_without_hold_is_due() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let entry = TaskEntry {
        when: Some(vec!["ci=passed".to_owned()]),
        ..spawn_entry()
    };
    let timing = TaskTiming::evaluate(
        &parse_trigger("ready", &entry),
        catalog::TaskSource::Config,
        None,
        Some(seconds_before(now.timestamp(), 1)),
        None,
        &now,
    )
    .with_condition(
        &when::Verdict {
            truth: Some(true),
            readings: Default::default(),
            unread: Default::default(),
        },
        None,
        now.timestamp(),
    );
    assert!(matches!(timing.state(), TaskTimingState::Due(_)));
    assert_eq!(timing.state().condition_label().as_deref(), Some("due"));
}

#[test]
fn condition_rows_validate_describe_and_have_standing_lifetimes() {
    let mut entry = TaskEntry {
        when: Some(vec!["team.stage=Done".to_owned(), "ci=passed".to_owned()]),
        hold: Some("30m".to_owned()),
        repeat: true,
        ..spawn_entry()
    };
    assert_eq!(
        parse_trigger("ship", &entry).unwrap().describe(),
        "when team.stage=Done && ci=passed, for 30m"
    );
    assert!(!ephemeral_lifetime(&entry));
    entry.repeat = false;
    assert!(parse_trigger("ship", &entry).unwrap().once);
    assert!(ephemeral_lifetime(&entry));
    for field in ["cron", "signal", "watch", "deadline"] {
        let mut conflict = entry.clone();
        match field {
            "cron" => conflict.cron = Some("0 * * * *".to_owned()),
            "signal" => conflict.signal = Some("ci.passed".to_owned()),
            "watch" => conflict.watch = Some(WatchSpec::Command("true".to_owned())),
            "deadline" => conflict.deadline = Some(Timestamp::UNIX_EPOCH),
            _ => unreachable!(),
        }
        assert!(
            matches!(
                parse_trigger("ship", &conflict),
                Err(ScheduleErr::TriggerConflict { .. })
            ),
            "{field}"
        );
    }
    for hold in ["0s", "0m", "1w", "-1s", "abc"] {
        entry.hold = Some(hold.to_owned());
        assert!(
            parse_trigger("ship", &entry)
                .unwrap_err()
                .to_string()
                .contains("for")
        );
    }
    entry.when = None;
    assert!(
        parse_trigger("ship", &entry)
            .unwrap_err()
            .to_string()
            .contains("without `when`")
    );
}

#[test]
fn fire_at_rows_are_ephemeral_absolute_one_shots() {
    let at = zdt(2026, 6, 24, 13, 0, 0);
    let entry = TaskEntry {
        fire_at: Some(at.timestamp()),
        ..spawn_entry()
    };
    let parsed = parse_trigger("reset", &entry).unwrap();
    let Trigger::Schedule(schedule) = &parsed.trigger else {
        panic!("a fire-at row is a clock trigger: {parsed:?}");
    };
    assert!(schedule.once);
    assert!(ephemeral_lifetime(&entry));
    let local = at
        .timestamp()
        .to_zoned_datetime(crate::config::MachineConfig::load_lenient().time_zone());
    assert_eq!(
        parsed.describe(),
        local.strftime("once at %Y-%m-%d %H:%M").to_string()
    );
    let conflict = TaskEntry {
        cron: Some("0 * * * *".to_owned()),
        ..entry.clone()
    };
    assert!(matches!(
        parse_trigger("reset", &conflict),
        Err(ScheduleErr::TimeConflict { .. })
    ));
    for field in ["signal", "when", "watch"] {
        let mut conflict = entry.clone();
        match field {
            "signal" => conflict.signal = Some("ci.passed".to_owned()),
            "when" => conflict.when = Some(vec!["ci=passed".to_owned()]),
            "watch" => conflict.watch = Some(WatchSpec::Command("true".to_owned())),
            _ => unreachable!(),
        }
        assert!(
            matches!(
                parse_trigger("reset", &conflict),
                Err(ScheduleErr::TriggerConflict { .. })
            ),
            "{field}"
        );
    }
}

#[test]
fn fire_at_is_due_and_next_exactly_at_its_instant() {
    let at = zdt(2026, 6, 24, 13, 0, 0);
    let entry = TaskEntry {
        fire_at: Some(at.timestamp()),
        ..spawn_entry()
    };
    let schedule = schedule_of(&entry);
    let early = zdt(2026, 6, 24, 12, 59, 59);
    let armed = before(&at, 3600);
    assert!(!schedule.due(armed, &early), "before the instant");
    assert!(schedule.due(armed, &at), "at the instant");
    assert!(
        !schedule.due(at.timestamp(), &after_zoned(&at, 60)),
        "stamped at the instant"
    );
    assert_eq!(schedule.next_after(armed, &early), Some(at.timestamp()));
    assert_eq!(schedule.next_after(at.timestamp(), &at), None);

    let parsed = parse_trigger("reset", &entry);
    let timing = |last_fire, now: &ZonedDateTime| {
        TaskTiming::evaluate(
            &parsed,
            catalog::TaskSource::Config,
            None,
            last_fire,
            None,
            now,
        )
        .state()
    };
    assert_eq!(
        timing(None, &early),
        TaskTimingState::Upcoming(at.timestamp()),
        "unseen rows show the instant"
    );
    assert_eq!(
        timing(None, &at),
        TaskTimingState::Due(at.timestamp()),
        "unseen past-due rows are due"
    );
    assert_eq!(
        timing(Some(armed), &at),
        TaskTimingState::Due(at.timestamp())
    );
    assert_eq!(
        timing(Some(at.timestamp()), &after_zoned(&at, 60)),
        TaskTimingState::NoOccurrence,
        "a fired instant has no next fire"
    );
}

fn after_zoned(now: &ZonedDateTime, seconds: i64) -> ZonedDateTime {
    after(now, seconds).to_zoned_datetime(now.time_zone().clone())
}

pub(super) fn zdt(
    year: i16,
    month: i8,
    day: i8,
    hour: i8,
    minute: i8,
    second: i8,
) -> ZonedDateTime {
    date(year, month, day)
        .at(hour, minute, second, 0)
        .in_tz("UTC")
        .expect("zoned test time")
}

pub(super) fn seconds_before(ts: Timestamp, seconds: i64) -> Timestamp {
    Timestamp::from_second(ts.as_second() - seconds).expect("shifted timestamp")
}

/// A last-fire stamp `seconds` before `now`.
fn before(now: &ZonedDateTime, seconds: i64) -> Timestamp {
    seconds_before(now.timestamp(), seconds)
}

/// An occurrence `seconds` after `now`.
fn after(now: &ZonedDateTime, seconds: i64) -> Timestamp {
    now.timestamp()
        .checked_add(SignedDuration::from_secs(seconds))
        .expect("shifted timestamp")
}

fn entry(cron: Option<&str>) -> TaskEntry {
    TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        cron: cron.map(ToOwned::to_owned),
        ..TaskEntry::default()
    }
}

fn spawn_entry() -> TaskEntry {
    TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        ..TaskEntry::default()
    }
}

/// A repeating row of `kind` under `overlap = 'allow'`, every field its kind needs set.
fn allow_entry(kind: LaunchKind) -> TaskEntry {
    let shell = kind == LaunchKind::Shell;
    TaskEntry {
        kind: Some(kind),
        target: (!shell).then(|| "claude".to_owned()),
        args: vec!["true".to_owned()],
        timeout: shell.then(|| "1m".to_owned()),
        cron: Some("0 * * * *".to_owned()),
        overlap: Some(crate::config::OverlapPolicy::Allow),
        ..TaskEntry::default()
    }
}

fn wait_target() -> TaskTarget {
    TaskTarget {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        session: "sess".into(),
        handle: "@claude".to_owned(),
    }
}

fn schedule_of(entry: &TaskEntry) -> Schedule {
    parse_schedule("m", entry).expect("parse").schedule
}

fn cron(expr: &str) -> Schedule {
    schedule_of(&entry(Some(expr)))
}

/// Each accepted action shape with its kind predicates, then every way the
/// action fields contradict each other and the message that names the fix.
#[test]
fn task_action_from_entry_maps_field_combinations() {
    for (entry, kind) in [
        (spawn_entry(), TaskActionKind::Shell),
        (
            TaskEntry {
                wait: Some(wait_target()),
                ..TaskEntry::default()
            },
            TaskActionKind::Deliver,
        ),
        (
            TaskEntry {
                kind: Some(LaunchKind::Workflow),
                target: Some("review".into()),
                ..TaskEntry::default()
            },
            TaskActionKind::Workflow,
        ),
        (
            TaskEntry {
                kind: Some(LaunchKind::Agent),
                target: Some("claude".into()),
                args: vec!["-p".into(), "fix".into()],
                ..TaskEntry::default()
            },
            TaskActionKind::Agent,
        ),
        (
            TaskEntry {
                kind: Some(LaunchKind::Team),
                target: Some("forge#lane".into()),
                ..TaskEntry::default()
            },
            TaskActionKind::Team,
        ),
        (allow_entry(LaunchKind::Agent), TaskActionKind::Agent),
    ] {
        let action = TaskAction::from_entry("task", &entry).expect("valid action");
        assert_eq!(action.kind(), kind, "{entry:?}");
    }

    for (entry, message) in [
        (
            TaskEntry {
                wait: Some(wait_target()),
                ..spawn_entry()
            },
            "loop task `task` sets `args` beside `wait`; keep exactly one action",
        ),
        (
            TaskEntry {
                timeout: None,
                ..spawn_entry()
            },
            "loop task `task` is a shell row without `timeout`; set `timeout = \"2h\"`, or delete the task and re-add it with `rimz loop add`",
        ),
        (
            TaskEntry::default(),
            "loop task `task` has no `args` and no `kind`; delete the task and re-add it with `rimz loop add`",
        ),
        (
            TaskEntry {
                kind: Some(LaunchKind::Agent),
                timeout: None,
                ..TaskEntry::default()
            },
            "loop task `task` of kind `agent` has no `target`; delete the task and re-add it with `rimz loop add`",
        ),
        (
            TaskEntry {
                kind: Some(LaunchKind::Workflow),
                target: Some("review".into()),
                ..spawn_entry()
            },
            "loop task `task` of kind `workflow` sets `timeout`; remove it; a workflow task's run takes `--timeout` in its arguments after `--`",
        ),
        (
            TaskEntry {
                target: Some("review".into()),
                ..spawn_entry()
            },
            "loop task `task` of kind `shell` sets `target`; a shell row runs `args` alone; re-add it with a kind flag",
        ),
        (
            allow_entry(LaunchKind::Shell),
            "loop task `task` sets `overlap`; `allow` needs fires that run side by side, and a shell task holds one unfinished run per checkout",
        ),
        (
            allow_entry(LaunchKind::Workflow),
            "loop task `task` sets `overlap`; `allow` needs fires that run side by side, and a workflow task holds one unfinished run per checkout",
        ),
        (
            allow_entry(LaunchKind::Team),
            "loop task `task` sets `overlap`; `allow` needs fires that run side by side, and a team task's fires launch the same team into one lane",
        ),
        (
            TaskEntry {
                once_per_checkout: Some(true),
                ..allow_entry(LaunchKind::Agent)
            },
            "loop task `task` sets `overlap`; `allow` launches later fires beside earlier ones, and `once-per-checkout` starts nothing more in a checkout this task launched in",
        ),
        (
            TaskEntry {
                each_worktree: true,
                ..allow_entry(LaunchKind::Agent)
            },
            "loop task `task` sets `overlap`; an each-worktree task takes no overlap policy, since it fires per checkout",
        ),
        (
            TaskEntry {
                cron: None,
                ..allow_entry(LaunchKind::Agent)
            },
            "loop task `task` sets `overlap`; a one-shot fires once, so no later fire overlaps it",
        ),
        (
            TaskEntry {
                worktree: Some(String::new()),
                ..spawn_entry()
            },
            "loop task `task` is not a row this RimZ takes (`worktree`: invalid worktree name ``; use letters, numbers, `_`, `-`, with `/` separating branch-style segments; omit the channel's leading `#` (use `feat-a` for `#feat-a`)); delete the task and re-add it with `rimz loop add`",
        ),
        (
            TaskEntry {
                worktree: Some("a b".into()),
                ..spawn_entry()
            },
            "loop task `task` is not a row this RimZ takes (`worktree`: invalid worktree name `a b`; use letters, numbers, `_`, `-`, with `/` separating branch-style segments; omit the channel's leading `#` (use `feat-a` for `#feat-a`)); delete the task and re-add it with `rimz loop add`",
        ),
    ] {
        let err = TaskAction::from_entry("task", &entry).expect_err("invalid action");
        assert_eq!(err.to_string(), message);
    }
}

#[test]
fn a_row_with_a_key_outside_the_row_refuses_with_the_re_add_message() {
    let entry: TaskEntry =
        toml::from_str("agent = 'codex'\nprompt = 'fix'\ncron = '0 * * * *'").unwrap();
    let err = TaskAction::from_entry("old", &entry).expect_err("old row refuses");
    let message = err.to_string();
    assert!(
        message.starts_with("loop task `old` is not a row this RimZ takes (unknown field `agent`")
            && message.ends_with("; delete the task and re-add it with `rimz loop add`"),
        "{message}"
    );
    // The row keeps none of its fields, so every trigger reader reads the refusal, never a
    // missing firing time.
    assert_eq!(
        parse_trigger("old", &entry).map_err(|error| error.to_string()),
        Err(message)
    );
}

#[test]
fn on_belongs_to_a_watch_and_refuses_on_a_command_or_signal_delivery_row() {
    for row in [
        "args=['true']\ntimeout='1m'\ncron='0 * * * *'\non='success'",
        "wait={kind='codex', session='s', handle='@x'}\nteam='forge#root'\nsignal='deploy.done'\non='success'",
    ] {
        let entry: TaskEntry = toml::from_str(row).unwrap();
        assert_eq!(
            TaskAction::from_entry("task", &entry)
                .unwrap_err()
                .to_string(),
            "loop task `task` is not a row this RimZ takes (`on` belongs to a watch or a booking); delete the task and re-add it with `rimz loop add`",
            "{row}"
        );
    }
    let mut watch: TaskEntry =
        toml::from_str("wait={kind='codex', session='s', handle='@x'}\non='success'").unwrap();
    watch.watch = Some(WatchSpec::Command("true".to_owned()));
    assert!(TaskAction::from_entry("task", &watch).is_ok());
}

/// `fresh-worktree` is no longer a row key: a row an older RimZ wrote with it refuses alone,
/// as any key outside the row does.
#[test]
fn a_fresh_worktree_row_refuses_with_the_re_add_message() {
    let entry: TaskEntry =
        toml::from_str("fresh-worktree='night'\nroot='/r'\nargs=['true']\ntimeout='1m'").unwrap();
    let message = TaskAction::from_entry("night", &entry)
        .expect_err("old row refuses")
        .to_string();
    assert!(
        message.starts_with(
            "loop task `night` is not a row this RimZ takes (unknown field `fresh-worktree`"
        ) && message.ends_with("; delete the task and re-add it with `rimz loop add`"),
        "{message}"
    );
}

/// An older agent or team launch row whose `args` carry `--fresh` before `--` is refused at decode
/// (setting `refused` so its trigger fails and it never fires) and through `from_entry` with the
/// re-add message naming `--existing`. Arguments after `--`, a hand-written `agents resume` row,
/// shell rows, and workflow rows are left alone.
#[test]
fn a_launch_row_with_fresh_arg_refuses_with_the_re_add_message() {
    let refused = [
        (
            "agent-fresh",
            "kind='agent'\ntarget='worker'\nworktree='demo'\nargs=['--fresh', 'go']\nroot='/r'\ncron='0 * * * *'",
        ),
        (
            "team-fresh",
            "kind='team'\ntarget='forge'\nworktree='demo'\nargs=['--fresh', 'ship']\nroot='/r'\ncron='0 * * * *'",
        ),
        (
            "agent-fresh-eq",
            "kind='agent'\ntarget='worker'\nworktree='demo'\nargs=['--fresh=1', 'go']\nroot='/r'\ncron='0 * * * *'",
        ),
        (
            "agent-prompt-and-fresh",
            "kind='agent'\ntarget='worker'\nworktree='demo'\nargs=['--prompt', '--fresh', '--fresh']\nroot='/r'\ncron='0 * * * *'",
        ),
        (
            "team-fresh-before-terminator",
            "kind='team'\ntarget='forge'\nworktree='demo'\nargs=['--fresh', '--', 'ship']\nroot='/r'\ncron='0 * * * *'",
        ),
    ]
    .map(|(name, raw)| {
        let entry: TaskEntry = toml::from_str(raw).unwrap();
        let message = TaskAction::from_entry(name, &entry)
            .err()
            .map(|err| err.to_string());
        let trigger_err = parse_trigger(name, &entry).err().map(|err| err.to_string());
        let expected = format!(
            "loop task `{name}` is not a row this RimZ takes (`args` carries `--fresh`; use `--existing` instead); delete the task and re-add it with `rimz loop add`"
        );
        (
            name,
            entry.refused.is_some()
                && message.as_deref() == Some(expected.as_str())
                && trigger_err.as_deref() == Some(expected.as_str()),
            message,
            trigger_err,
        )
    });
    assert!(
        refused.iter().all(|(_, ok, _, _)| *ok),
        "expected every old `--fresh` launch row to refuse at decode, action, and trigger: {refused:#?}"
    );

    let accepted = [
        (
            "after-terminator",
            "kind='agent'\ntarget='worker'\nargs=['go', '--', '--fresh']\nroot='/r'\ncron='0 * * * *'",
        ),
        (
            "team-after-terminator",
            "kind='team'\ntarget='forge'\nargs=['--', '--fresh']\nroot='/r'\ncron='0 * * * *'",
        ),
        (
            "agent-prompt-eq-fresh",
            "kind='agent'\ntarget='worker'\nargs=['--prompt=--fresh']\nroot='/r'\ncron='0 * * * *'",
        ),
        (
            "agent-prompt-fresh",
            "kind='agent'\ntarget='worker'\nargs=['--prompt', '--fresh']\nroot='/r'\ncron='0 * * * *'",
        ),
        (
            "agent-resume-fresh",
            "kind='agent'\ntarget='resume'\nargs=['#demo', '--fresh']\nroot='/r'\ncron='0 * * * *'",
        ),
        (
            "shell-row",
            "args=['echo', '--fresh']\ntimeout='1m'\nroot='/r'\ncron='0 * * * *'",
        ),
        (
            "workflow-row",
            "kind='workflow'\ntarget='ship'\nargs=['--fresh']\nroot='/r'\ncron='0 * * * *'",
        ),
    ]
    .map(|(name, raw)| {
        let entry: TaskEntry = toml::from_str(raw).unwrap();
        (
            name,
            entry.refused.clone(),
            TaskAction::from_entry(name, &entry).err(),
            parse_trigger(name, &entry).err(),
        )
    });
    assert!(
        accepted
            .iter()
            .all(|(_, refused, action, trigger)| refused.is_none()
                && action.is_none()
                && trigger.is_none()),
        "expected non-launch, resume, and post-terminator `--fresh` rows to load: {accepted:#?}"
    );
}

/// A launch row's `worktree` reaches its launch as one `-w` right after the target, ahead of
/// the tail; a shell row keeps it for its own fire. A delivery row and an each-worktree row
/// refuse it, since each is placed otherwise.
#[test]
fn a_rows_worktree_is_handed_to_its_launch_before_the_tail() {
    for (kind, head) in [
        ("agent", "agents worker"),
        ("team", "teams launch forge"),
        ("workflow", "workflow run worker"),
    ] {
        let target = if kind == "team" { "forge" } else { "worker" };
        let entry: TaskEntry = toml::from_str(&format!(
            "kind='{kind}'\ntarget='{target}'\nworktree='deps'\nargs=['go']\nroot='/r'\ncron='0 * * * *'"
        ))
        .unwrap();
        let shape = TaskShape::compile("t", &entry);
        let TaskAction::Launch(launch) = shape.action().unwrap() else {
            panic!("{kind}: {shape:?}");
        };
        assert_eq!(
            launch.argv().join(" "),
            format!("{head} -w deps go"),
            "{kind}"
        );
    }
    let shell: TaskEntry =
        toml::from_str("worktree='deps'\nargs=['true']\ntimeout='1m'\nroot='/r'\ncron='0 * * * *'")
            .unwrap();
    assert_eq!(
        TaskShape::compile("t", &shell).action(),
        Ok(&TaskAction::Shell(vec!["true".to_owned()]))
    );
    for fields in [
        "each-worktree=true\nargs=['true']\ntimeout='1m'\ncron='0 * * * *'",
        "wait={kind='codex', session='s', handle='@x'}\nteam='forge#root'\nsignal='deploy.done'",
    ] {
        let entry: TaskEntry =
            toml::from_str(&format!("worktree='deps'\nroot='/r'\n{fields}")).unwrap();
        let message = TaskAction::from_entry("t", &entry)
            .expect_err(fields)
            .to_string();
        assert!(message.contains("`worktree`"), "{fields}: {message}");
    }
}

#[test]
fn overlap_is_refused_on_every_unsupported_shape_and_invalid_limit() {
    // Repeating clock and condition tasks overlap on their live run.
    for fields in [
        "args=['true']\ntimeout='1m'\ncron='0 * * * *'",
        "args=['true']\ntimeout='1m'\nwhen=['team.stage=Done']\nrepeat=true",
    ] {
        let entry: crate::config::TaskEntry =
            toml::from_str(&format!("overlap='coalesce'\n{fields}")).unwrap();
        let shape = TaskShape::compile("busy", &entry);
        assert!(
            shape.action().is_ok(),
            "overlap must admit {fields}: {shape:?}"
        );
    }
    for (fields, reason) in [
        (
            "args=['true']\ntimeout='1m'\nfire-at='2030-01-01T00:00:00Z'",
            "one-shot",
        ),
        (
            "args=['true']\ntimeout='1m'\nwhen=['team.stage=Done']",
            "one-shot",
        ),
        (
            "args=['true']\ntimeout='1m'\ncron='0 * * * *'\ndeadline='2030-01-01T00:00:00Z'",
            "one-shot",
        ),
        (
            "wait={kind='claude',session='s',handle='@a'}\nteam='forge#root'\nsignal='deploy.done'",
            "no run to overlap",
        ),
        (
            "args=['true']\ntimeout='1m'\ncron='0 * * * *'\noverlap-limit=2",
            "queue",
        ),
        (
            "args=['true']\ntimeout='1m'\neach-worktree=true\nwhen=['team.stage=Done']\nrepeat=true",
            "per checkout",
        ),
    ] {
        let entry: crate::config::TaskEntry =
            toml::from_str(&format!("overlap='coalesce'\n{fields}")).unwrap();
        let shape = TaskShape::compile("busy", &entry);
        assert!(shape.action().is_err(), "overlap must refuse {fields}");
        assert!(shape.action().unwrap_err().to_string().contains(reason));
    }
    for fields in ["overlap-limit=2", "overlap='queue'\noverlap-limit=0"] {
        let entry: crate::config::TaskEntry = toml::from_str(&format!(
            "args=['true']\ntimeout='1m'\ncron='0 * * * *'\n{fields}"
        ))
        .unwrap();
        assert!(
            TaskShape::compile("busy", &entry).action().is_err(),
            "invalid overlap-limit must be refused: {fields}"
        );
    }
}

/// A row compiles into independent action and timing halves, so a malformed
/// schedule leaves the action observable.
#[test]
fn task_shape_compiles_action_and_timing_independently() {
    let shape = TaskShape::compile(
        "morning",
        &TaskEntry {
            cron: Some("0 7 * * *".to_owned()),
            fire_at: Some(Timestamp::UNIX_EPOCH),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            ..TaskEntry::default()
        },
    );
    assert_eq!(
        shape.action(),
        Ok(&TaskAction::Shell(vec!["true".to_owned()]))
    );
    assert!(matches!(
        shape.trigger(),
        Err(ScheduleErr::TimeConflict { .. })
    ));
}

/// A cron row's shape and the line a listing renders. `describe` is a total projection of the
/// parsed schedule, so the structural assertion below pins the shape it renders from.
#[test]
fn parse_schedule_accepts_a_cron_timing() {
    let parsed = parse_schedule("m", &entry(Some("0 7 * * 1-5"))).expect("parse");
    assert_eq!(parsed.describe(), "cron `0 7 * * 1-5`");
    assert_eq!(
        schedule_of(&entry(Some("0 7 * * 1-5"))),
        cron("0 7 * * 1-5")
    );
    // A repeat cadence always outlives its fire.
    assert!(!parsed.once);
}

/// Every `ScheduleErr` variant with a field combination that raises it.
#[test]
fn parse_schedule_rejects_invalid_timing_fields() {
    let name = || "m".to_owned();
    let bad_cron = |value: &str| ScheduleErr::BadCron {
        name: name(),
        value: value.to_owned(),
    };

    let conflict = TaskEntry {
        fire_at: Some(Timestamp::UNIX_EPOCH),
        ..entry(Some("0 7 * * *"))
    };
    for (entry, expected) in [
        (conflict, ScheduleErr::TimeConflict { name: name() }),
        (entry(None), ScheduleErr::NoTime { name: name() }),
        (entry(Some("0 7 * *")), bad_cron("0 7 * *")),
    ] {
        assert_eq!(parse_schedule("m", &entry), Err(expected), "{entry:?}");
    }
    assert_eq!(
        ScheduleErr::NoTime { name: name() }.to_string(),
        "schedule `m` needs a firing time: set `cron = \"...\"`"
    );
}

#[test]
fn parse_trigger_accepts_signal_and_watch_forms() {
    let signal = TaskEntry {
        signal: Some("ci.failed".to_owned()),
        matches: Some(std::collections::BTreeMap::from([
            ("result".to_owned(), "failure".to_owned()),
            ("attempt".to_owned(), "2".to_owned()),
        ])),
        ..spawn_entry()
    };
    assert_eq!(
        parse_trigger("ci", &signal),
        Ok(ParsedTrigger {
            trigger: Trigger::Signal {
                selector: "ci.failed".parse().unwrap(),
                matches: signal.matches.clone().unwrap(),
            },
            once: true,
        })
    );

    assert_eq!(
        parse_trigger(
            "watch",
            &TaskEntry {
                watch: Some(WatchSpec::Command("cargo test".to_owned())),
                ..spawn_entry()
            }
        ),
        Ok(ParsedTrigger {
            trigger: Trigger::Watch(WatchSpec::Command("cargo test".to_owned())),
            once: true,
        })
    );
}

#[test]
fn parse_trigger_rejects_conflicting_fields() {
    for (entry, expected) in [
        (
            TaskEntry {
                signal: Some("ci.failed".to_owned()),
                cron: Some("*/5 * * * *".to_owned()),
                ..spawn_entry()
            },
            ScheduleErr::TriggerConflict {
                name: "task".to_owned(),
            },
        ),
        (
            TaskEntry {
                matches: Some(std::collections::BTreeMap::new()),
                cron: Some("*/5 * * * *".to_owned()),
                ..spawn_entry()
            },
            ScheduleErr::MatchWithoutSignal {
                name: "task".to_owned(),
            },
        ),
        (
            TaskEntry {
                cron: Some("*/5 * * * *".to_owned()),
                repeat: true,
                ..spawn_entry()
            },
            ScheduleErr::RepeatWithoutSignal {
                name: "task".to_owned(),
            },
        ),
        (
            TaskEntry {
                signal: Some("CI.finished".to_owned()),
                ..spawn_entry()
            },
            ScheduleErr::Selector(crate::harness::signal::SelectorErr::BadSignal {
                name: "task".to_owned(),
                value: "CI.finished".to_owned(),
            }),
        ),
        (
            TaskEntry {
                watch: Some(WatchSpec::Command("  ".to_owned())),
                ..spawn_entry()
            },
            ScheduleErr::BadWatch {
                name: "task".to_owned(),
            },
        ),
        (
            TaskEntry {
                when: Some(vec!["ci=passed || window.5h.left>=40".to_owned()]),
                ..spawn_entry()
            },
            ScheduleErr::WindowWithoutProvider {
                name: "task".to_owned(),
            },
        ),
    ] {
        assert_eq!(parse_trigger("task", &entry), Err(expected), "{entry:?}");
    }
    let windowed = TaskEntry {
        when: Some(vec!["window.5h.left>=40".to_owned()]),
        provider: Some(crate::ids::AgentKind::new_unchecked("claude")),
        ..spawn_entry()
    };
    assert!(parse_trigger("task", &windowed).is_ok());
}

#[test]
fn wildcard_matches_require_present_keys_and_preserve_exact_filters() {
    use crate::harness::signal::SignalResolution::{Deliver, Excluded};
    for (selector, matches, payload, expected) in [
        (
            "pr.conflicted",
            vec![("branch", "*")],
            serde_json::json!({"branch":"feature"}),
            Deliver,
        ),
        (
            "pr.conflicted",
            vec![("branch", "*")],
            serde_json::json!({"branch":42}),
            Deliver,
        ),
        (
            "pr.conflicted",
            vec![("branch", "*")],
            serde_json::json!({"branch":null}),
            Deliver,
        ),
        (
            "pr.conflicted",
            vec![("branch", "*")],
            serde_json::json!({}),
            Excluded,
        ),
        (
            "pr.conflicted",
            vec![("branch", "feat/*")],
            serde_json::json!({"branch":"feat/x"}),
            Excluded,
        ),
        (
            "pr.conflicted",
            vec![("branch", "feat/*")],
            serde_json::json!({"branch":"feat/*"}),
            Deliver,
        ),
        (
            "team.stage",
            vec![("team", "*"), ("to", "Done")],
            serde_json::json!({"team":"a", "instance":"a#one", "to":"Done"}),
            Deliver,
        ),
        (
            "team.stage",
            vec![("team", "*"), ("to", "Done")],
            serde_json::json!({"team":"b", "instance":"b#two", "to":"Done"}),
            Deliver,
        ),
        (
            "team.stage",
            vec![("team", "*"), ("to", "Done")],
            serde_json::json!({"team":"a", "to":"Review"}),
            Excluded,
        ),
        (
            "team.stage",
            vec![("team", "*"), ("to", "Done")],
            serde_json::json!({"team":"a"}),
            Excluded,
        ),
    ] {
        let trigger = Trigger::Signal {
            selector: selector.parse().unwrap(),
            matches: matches
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
        };
        let signal = crate::harness::signal::Signal {
            name: selector.parse().unwrap(),
            payload: payload.as_object().unwrap().clone(),
            source: crate::store::event::SignalSource::Cli,
            watch: None,
        };
        assert_eq!(trigger.resolve("task", &signal), expected, "{payload}");
    }
    let wildcard = Trigger::Signal {
        selector: "pr.conflicted".parse().unwrap(),
        matches: std::collections::BTreeMap::from([("branch".to_owned(), "*".to_owned())]),
    };
    assert_eq!(wildcard.describe(), "on pr.conflicted [branch=*]");
}

#[test]
fn triggers_match_names_and_top_level_payload_values() {
    let signal = crate::harness::signal::Signal {
        name: "ci.failed".parse().unwrap(),
        payload: serde_json::Map::from_iter([
            ("result".to_owned(), serde_json::json!("failure")),
            ("attempt".to_owned(), serde_json::json!(2)),
        ]),
        source: crate::store::event::SignalSource::Cli,
        watch: None,
    };
    let matching = Trigger::Signal {
        selector: "ci.failed".parse().unwrap(),
        matches: std::collections::BTreeMap::from([
            ("attempt".to_owned(), "2".to_owned()),
            ("result".to_owned(), "failure".to_owned()),
        ]),
    };
    use crate::harness::signal::SignalResolution::{Deliver, Excluded, Ignore, Skip};
    assert_eq!(matching.resolve("task", &signal), Deliver);
    assert_eq!(
        Trigger::Schedule(parse_schedule("task", &entry(Some("*/5 * * * *"))).unwrap())
            .resolve("task", &signal),
        Ignore
    );
    let watch = Trigger::Watch(WatchSpec::Command("true".to_owned()));
    assert_eq!(watch.resolve("task", &signal), Ignore);
    assert_eq!(
        watch.resolve(
            "task",
            &crate::harness::signal::Signal {
                name: "wait.task".parse().unwrap(),
                ..signal.clone()
            }
        ),
        Deliver
    );
    assert_eq!(
        watch.resolve(
            "other",
            &crate::harness::signal::Signal {
                name: "wait.task".parse().unwrap(),
                ..signal.clone()
            }
        ),
        Ignore
    );
    for (selector, matches, expected) in [
        ("ci.started", std::collections::BTreeMap::new(), Skip),
        (
            "ci.failed",
            std::collections::BTreeMap::from([("result".to_owned(), "success".to_owned())]),
            Excluded,
        ),
        (
            "ci.failed",
            std::collections::BTreeMap::from([("missing".to_owned(), "value".to_owned())]),
            Excluded,
        ),
        (
            "ci.started",
            std::collections::BTreeMap::from([("result".to_owned(), "success".to_owned())]),
            Ignore,
        ),
    ] {
        assert_eq!(
            Trigger::Signal {
                selector: selector.parse().unwrap(),
                matches
            }
            .resolve("task", &signal),
            expected
        );
    }
}

#[test]
fn signal_selectors_observe_only_matching_family_payloads() {
    use crate::harness::signal::SignalResolution::{Deliver, Excluded, Ignore, Skip};
    for (selector, emitted, path, expected) in [
        ("ci.failed", "ci.failed", "/worktree", Deliver),
        ("ci.failed", "ci.passed", "/worktree", Skip),
        ("ci.*", "ci.passed", "/worktree", Deliver),
        ("ci.*", "ci.failed", "/elsewhere", Excluded),
        ("ci.failed", "ci.passed", "/elsewhere", Ignore),
        ("ci.*", "pr.merged", "/worktree", Ignore),
        ("deploy.finished", "deploy.started", "/worktree", Skip),
        ("deploy.*", "deploy.started", "/worktree", Deliver),
        ("deploy.*", "deployment.finished", "/worktree", Ignore),
    ] {
        let trigger = Trigger::Signal {
            selector: selector.parse().unwrap(),
            matches: std::collections::BTreeMap::from([(
                "path".to_owned(),
                "/worktree".to_owned(),
            )]),
        };
        let signal = crate::harness::signal::Signal {
            name: emitted.parse().unwrap(),
            payload: serde_json::Map::from_iter([("path".to_owned(), serde_json::json!(path))]),
            source: crate::store::event::SignalSource::Cli,
            watch: None,
        };
        assert_eq!(
            trigger.resolve("task", &signal),
            expected,
            "{selector}: {emitted} {path}"
        );
        assert_eq!(
            trigger.describe(),
            format!("on {selector} [path=/worktree]")
        );
    }
}

#[test]
fn a_signal_trigger_names_why_it_would_not_deliver_a_carried_signal() {
    let signal = |name: &str, payload: serde_json::Value| crate::harness::signal::Signal {
        name: name.parse().unwrap(),
        payload: payload.as_object().unwrap().clone(),
        source: crate::store::event::SignalSource::Cli,
        watch: None,
    };
    let trigger = |entry: TaskEntry| ParsedTrigger {
        trigger: parse_trigger("task", &entry).unwrap().trigger,
        once: false,
    };
    let subscription = |selector: &str, matches: &[(&str, &str)]| {
        trigger(TaskEntry {
            signal: Some(selector.to_owned()),
            matches: Some(
                matches
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                    .collect(),
            ),
            repeat: true,
            ..spawn_entry()
        })
    };
    let prod = serde_json::json!({"env": "prod", "region": "eu"});
    for (row, carried, expected) in [
        (
            subscription("deploy.*", &[("env", "prod")]),
            signal("deploy.done", prod.clone()),
            None,
        ),
        (
            subscription("deploy.done", &[("env", "prod")]),
            signal("deploy.started", prod.clone()),
            Some(SignalMiss::Outside("deploy.done".to_owned())),
        ),
        (
            subscription("deploy.done", &[("env", "dev")]),
            signal("ci.failed", prod.clone()),
            Some(SignalMiss::Outside("deploy.done".to_owned())),
        ),
        (
            subscription(
                "deploy.*",
                &[("env", "dev"), ("owner", "*"), ("region", "eu")],
            ),
            signal("deploy.done", prod.clone()),
            Some(SignalMiss::Unmatched(vec![
                "env=dev".to_owned(),
                "owner=*".to_owned(),
            ])),
        ),
        (
            trigger(TaskEntry {
                cron: Some("0 * * * *".to_owned()),
                ..spawn_entry()
            }),
            signal("deploy.done", prod.clone()),
            None,
        ),
    ] {
        assert_eq!(row.signal_miss(&carried), expected, "{}", row.describe());
    }
}

#[test]
fn a_branch_row_signal_without_a_path_fires_only_branch_subscriptions() {
    use crate::harness::signal::SignalResolution::{Deliver, Excluded};
    let signal = crate::harness::signal::Signal {
        name: "ci.passed".parse().unwrap(),
        payload: serde_json::Map::from_iter([
            ("branch".to_owned(), serde_json::json!("feat/x")),
            (
                "repo".to_owned(),
                serde_json::json!("gh:github.com:org/repo"),
            ),
        ]),
        source: crate::store::event::SignalSource::Forge,
        watch: None,
    };
    for (key, value, expected) in [
        ("branch", "feat/x", Deliver),
        ("branch", "*", Deliver),
        ("branch", "other", Excluded),
        ("path", "/worktree", Excluded),
        ("path", "*", Excluded),
    ] {
        let trigger = Trigger::Signal {
            selector: "ci.*".parse().unwrap(),
            matches: std::collections::BTreeMap::from([(key.to_owned(), value.to_owned())]),
        };
        assert_eq!(trigger.resolve("task", &signal), expected, "{key}={value}");
    }
}

#[test]
fn obsolete_ci_finished_subscription_is_rejected_with_replacement() {
    for (selector, conclusion) in [("ci.finished", false), ("ci.failed", true), ("ci.*", true)] {
        let task = TaskEntry {
            signal: Some(selector.to_owned()),
            matches: conclusion.then(|| {
                std::collections::BTreeMap::from([("conclusion".to_owned(), "failure".to_owned())])
            }),
            ..spawn_entry()
        };
        let err = parse_trigger("ci", &task).unwrap_err();
        assert!(
            err.to_string()
                .contains("ci.finished was replaced by ci.passed, ci.failed, or 'ci.*'")
        );
    }
    assert!(
        parse_trigger(
            "custom",
            &TaskEntry {
                signal: Some("deploy.*".to_owned()),
                matches: Some(std::collections::BTreeMap::from([(
                    "conclusion".to_owned(),
                    "failure".to_owned()
                )])),
                ..spawn_entry()
            }
        )
        .is_ok()
    );
}

/// `due` on both sides of every occurrence edge, so a one-second slip in either
/// direction fails.
#[test]
fn schedule_due_at_occurrence_edges() {
    let quarter_hour = cron("*/15 * * * *");
    let weekday_cron = cron("0 7 * * 1-5");
    let every_wed = cron("30 7 * * wed");
    let every_mon = cron("30 7 * * mon");
    let daily = cron("30 7 * * *");

    let wed_0730 = zdt(2026, 6, 24, 7, 30, 0);
    let wed_0700 = zdt(2026, 6, 24, 7, 0, 0);
    let wed_0729 = zdt(2026, 6, 24, 7, 29, 59);
    let sat_0700 = zdt(2026, 6, 27, 7, 0, 0);
    let quarter = zdt(2026, 6, 24, 8, 30, 12);
    let off_minute = zdt(2026, 6, 24, 8, 31, 0);
    // Was `schedule` due at `now`, given a fire `ago` seconds earlier?
    let due = |schedule: &Schedule, now: &ZonedDateTime, ago| schedule.due(before(now, ago), now);

    assert!(
        due(&every_wed, &wed_0730, 60),
        "weekly cron at its occurrence"
    );
    assert!(
        !due(&every_wed, &wed_0730, 0),
        "weekly cron already fired today"
    );
    assert!(
        !due(&every_mon, &wed_0730, 86_400),
        "weekly cron off its weekday"
    );
    assert!(!due(&daily, &wed_0729, 86_400), "daily cron a second early");
    assert!(
        due(&quarter_hour, &quarter, 60),
        "cron on a matching minute"
    );
    assert!(
        !due(&quarter_hour, &quarter, 1),
        "cron already fired this minute"
    );
    assert!(!due(&quarter_hour, &off_minute, 60), "cron off its minute");
    assert!(due(&weekday_cron, &wed_0700, 60), "cron on a weekday");
    assert!(
        !due(&weekday_cron, &sat_0700, 60),
        "cron gated off the weekend"
    );
}

/// `next_after` for every schedule variant, including the bounded cron walk that
/// gives up rather than spinning.
#[test]
fn schedule_next_after_reports_the_following_occurrence() {
    let quarter_hour = cron("*/15 * * * *");
    let yearly = cron("0 0 1 1 *");
    let every_mon = cron("30 7 * * mon");
    let daily = cron("30 7 * * *");

    let morning = zdt(2026, 6, 24, 8, 0, 0);
    let before_quarter = zdt(2026, 6, 24, 8, 14, 12);
    let on_quarter = zdt(2026, 6, 24, 8, 30, 12);
    let jan_second = zdt(2026, 1, 2, 0, 0, 0);
    // The next occurrence at `now`, given a fire `ago` seconds earlier.
    let next =
        |schedule: &Schedule, now: &ZonedDateTime, ago| schedule.next_after(before(now, ago), now);

    assert_eq!(
        next(&every_mon, &morning, 2 * 86_400 + 1_800),
        Some(zdt(2026, 6, 29, 7, 30, 0).timestamp()),
        "weekly cron crosses the week from Mon Jun 22"
    );
    assert_eq!(
        next(&daily, &morning, 86_400 + 1_800),
        Some(zdt(2026, 6, 25, 7, 30, 0).timestamp()),
        "daily cron skips today's missed occurrence"
    );
    assert_eq!(
        next(&quarter_hour, &before_quarter, 60),
        Some(zdt(2026, 6, 24, 8, 15, 0).timestamp()),
        "cron walks to the next matching minute"
    );
    assert_eq!(
        next(&quarter_hour, &on_quarter, 60),
        Some(on_quarter.timestamp()),
        "cron reports its current matching minute once"
    );
    assert_eq!(
        next(&yearly, &jan_second, 60),
        Some(zdt(2027, 1, 1, 0, 0, 0).timestamp()),
        "a yearly cron reports next year's occurrence"
    );
}

/// Inputs to one [`TaskTiming::evaluate`] call. Defaults are a machine task
/// that has never fired and has no arming record.
struct Timing {
    source: catalog::TaskSource,
    held_item: Option<crate::trust::HeldItemRefusal>,
    last_fire: Option<Timestamp>,
    arming: Option<arming::Arming>,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            source: catalog::TaskSource::Config,
            held_item: None,
            last_fire: None,
            arming: None,
        }
    }
}

impl Timing {
    /// A task last fired `ago` seconds before the evaluation instant.
    fn fired(ago: i64, now: &ZonedDateTime) -> Self {
        Self {
            last_fire: Some(before(now, ago)),
            ..Self::default()
        }
    }

    fn blocked(self, refusal: crate::trust::HeldItemRefusal) -> Self {
        Self {
            source: catalog::TaskSource::Project,
            held_item: Some(refusal),
            ..self
        }
    }

    fn project(self) -> Self {
        Self {
            source: catalog::TaskSource::Project,
            held_item: None,
            ..self
        }
    }

    fn held(self, arming: arming::Arming) -> Self {
        Self {
            arming: Some(arming),
            ..self
        }
    }

    fn state(self, entry: &TaskEntry, now: &ZonedDateTime) -> TaskTimingState {
        TaskTiming::evaluate(
            &parse_trigger("task", entry),
            self.source,
            self.held_item.as_ref(),
            self.last_fire,
            self.arming.as_ref(),
            now,
        )
        .state()
    }
}

/// Display state resolves blocked ▸ disabled ▸ paused ▸ schedule, and an ended
/// hold becomes the effective last-fire edge so a task does not replay.
#[test]
fn task_timing_state_precedence_and_classification() {
    use TaskTimingState::{
        Blocked, Disabled, Due, Invalid, Listening, Paused, Unarmed, Upcoming, Watching,
    };

    let now = zdt(2026, 6, 24, 8, 10, 0);
    let interval = entry(Some("*/15 * * * *"));
    let invalid = entry(None);
    let changed = crate::trust::HeldItemRefusal::direct(
        crate::trust::ItemId::new(crate::trust::ItemKind::Task, "task"),
        crate::trust::ItemState::Changed,
        None,
        None,
    );
    let manual = arming::Arming {
        enabled: false,
        at: Some(now.timestamp()),
        pause_until: None,
        strikes: Some(3),
    };
    let timed = arming::Arming {
        enabled: true,
        at: Some(now.timestamp()),
        pause_until: Some(after(&now, 5 * 60)),
        strikes: None,
    };
    let ended = arming::Arming {
        enabled: true,
        at: Some(before(&now, 20 * 60)),
        pause_until: Some(before(&now, 5 * 60)),
        strikes: None,
    };

    // Every overlay row carries an unparseable entry, proving the overlay wins
    // over whatever the schedule half would have said.
    let overlay = |timing: Timing| timing.state(&invalid, &now);
    assert_eq!(
        overlay(Timing::default().blocked(changed.clone()).held(manual)),
        Blocked(changed.clone())
    );
    assert_eq!(
        overlay(Timing::default().held(manual)),
        Disabled(arming::DisabledReason::Strikes(3))
    );
    assert_eq!(
        overlay(Timing::default().project()),
        Disabled(arming::DisabledReason::NotEnabledHere)
    );
    assert_eq!(
        overlay(Timing::default().held(timed)),
        Paused(after(&now, 5 * 60))
    );
    assert_eq!(overlay(Timing::fired(0, &now)), Invalid);
    // A hand-written row whose cron the parser refuses reads invalid as compiled.
    let refused = TaskShape::compile("task", &entry(Some("0 9 * * L")));
    let fired = Timing::fired(0, &now);
    assert_eq!(
        TaskTiming::evaluate(
            &refused.trigger,
            fired.source,
            None,
            fired.last_fire,
            None,
            &now
        )
        .state(),
        Invalid
    );
    let refused_row = TaskEntry {
        refused: Some(crate::config::RefusedRow {
            raw: serde_json::Value::Null,
            detail: "bad row".to_owned(),
        }),
        ..entry(None)
    };
    assert_eq!(
        Timing::default().blocked(changed).state(&refused_row, &now),
        Invalid
    );
    assert_eq!(
        Timing::default().project().state(&refused_row, &now),
        Invalid
    );

    assert_eq!(Timing::default().state(&interval, &now), Unarmed);
    assert_eq!(
        Timing::default().state(
            &TaskEntry {
                signal: Some("ci.failed".to_owned()),
                ..spawn_entry()
            },
            &now
        ),
        Listening {
            name: "ci.failed".parse().unwrap()
        }
    );
    assert_eq!(
        Timing::default().state(
            &TaskEntry {
                watch: Some(WatchSpec::Command("cargo test".to_owned())),
                ..spawn_entry()
            },
            &now
        ),
        Watching {
            spec: WatchSpec::Command("cargo test".to_owned())
        }
    );
    assert_eq!(
        Timing::fired(10 * 60, &now).state(&interval, &now),
        Upcoming(after(&now, 5 * 60)),
    );
    // An ended pause moves the edge forward: the 08:00 occurrence after the last fire passed
    // while paused, and the pause lifted 5 minutes ago, so the next one is 08:15.
    assert_eq!(
        Timing::fired(20 * 60, &now)
            .held(ended)
            .state(&interval, &now),
        Upcoming(after(&now, 5 * 60)),
    );
    // A sparse cron expression still has a computable occurrence.
    assert_eq!(
        Timing::fired(60, &zdt(2026, 1, 2, 0, 0, 0))
            .state(&entry(Some("0 0 1 1 *")), &zdt(2026, 1, 2, 0, 0, 0)),
        Upcoming(zdt(2027, 1, 1, 0, 0, 0).timestamp()),
    );

    // Every schedule variant reaches Due through `next_after`, agreeing with the
    // `due` predicate that `schedule_due_at_occurrence_edges` pins directly.
    for (label, entry, timing) in [
        (
            "fire-at",
            TaskEntry {
                fire_at: Some(before(&now, 30)),
                ..spawn_entry()
            },
            Timing::fired(60, &now),
        ),
        ("cron", entry(Some("10 8 * * *")), Timing::fired(60, &now)),
    ] {
        assert!(matches!(timing.state(&entry, &now), Due(_)), "{label}");
    }
}

fn zoned_in(
    tz: &str,
    (year, month, day): (i16, i8, i8),
    (hour, minute, second): (i8, i8, i8),
) -> ZonedDateTime {
    date(year, month, day)
        .at(hour, minute, second, 0)
        .in_tz(tz)
        .expect("zoned test time")
}

#[test]
fn once_at_resolves_to_the_first_matching_instant_after_now() {
    for tz in ["UTC", "America/New_York"] {
        // Wednesday 2026-11-04, 14:01:20.
        let now = zoned_in(tz, (2026, 11, 4), (14, 1, 20));
        let at = |ymd, hm: (i8, i8)| zoned_in(tz, ymd, (hm.0, hm.1, 0)).timestamp();
        for (raw, expected, label) in [
            (
                "14:00",
                at((2026, 11, 5), (14, 0)),
                "earlier today is tomorrow",
            ),
            (
                "14:01",
                at((2026, 11, 5), (14, 1)),
                "the same minute is tomorrow",
            ),
            ("14:02", at((2026, 11, 4), (14, 2)), "later today is today"),
            (
                "2026-11-10 09:30",
                at((2026, 11, 10), (9, 30)),
                "a future date",
            ),
            (
                "wed 15:00",
                at((2026, 11, 4), (15, 0)),
                "today with the time ahead",
            ),
            (
                "Wednesday 14:00",
                at((2026, 11, 11), (14, 0)),
                "today with it passed",
            ),
            ("fri 09:00", at((2026, 11, 6), (9, 0)), "another day"),
            ("14:02 ", at((2026, 11, 4), (14, 2)), "a trailing space"),
            (" fri 09:00", at((2026, 11, 6), (9, 0)), "a leading space"),
        ] {
            assert_eq!(
                resolve_once_at("m", raw, &now),
                Ok(expected),
                "{tz} {raw}: {label}"
            );
        }
        for raw in ["2026-11-04 14:01", "2025-01-01 00:00"] {
            assert_eq!(
                resolve_once_at("m", raw, &now),
                Err(ScheduleErr::PastOnceAt {
                    name: "m".to_owned(),
                    value: raw.to_owned()
                }),
                "{tz} {raw}"
            );
        }
        for raw in [
            "7am",
            "24:00",
            "2026-11-10T09:30",
            "2026-11-10  09:30",
            "funday 09:00",
            "",
        ] {
            let error = resolve_once_at("m", raw, &now).unwrap_err();
            assert_eq!(
                error,
                ScheduleErr::BadOnceAt {
                    name: "m".to_owned(),
                    value: raw.to_owned()
                },
                "{tz} {raw:?}"
            );
            let message = error.to_string();
            for form in ["`HH:MM`", "`YYYY-MM-DD HH:MM`", "`<weekday> HH:MM`"] {
                assert!(message.contains(form), "{message}");
            }
        }
    }

    let new_york = "America/New_York";
    // Spring forward: 02:30 on 2027-03-14 does not exist and resolves past the gap.
    let spring = resolve_once_at("m", "02:30", &zoned_in(new_york, (2027, 3, 13), (12, 0, 0)))
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::get(new_york).unwrap());
    assert_eq!(
        (spring.date(), spring.hour(), spring.minute()),
        (date(2027, 3, 14), 3, 30)
    );
    // Fall back: 01:30 on 2026-11-01 happens twice; the first (EDT) wins.
    assert_eq!(
        resolve_once_at(
            "m",
            "sun 01:30",
            &zoned_in(new_york, (2026, 10, 31), (12, 0, 0))
        ),
        Ok("2026-11-01T05:30:00Z".parse().unwrap())
    );
}

#[test]
fn delayed_instant_rounds_up_to_the_next_whole_minute() {
    let now = zdt(2026, 11, 4, 14, 1, 20).timestamp();
    let minute = |day, hour, minute| Ok(zdt(2026, 11, day, hour, minute, 0).timestamp());
    let delayed = |delay| delayed_instant(delay, now).map_err(|error| error.to_string());
    assert_eq!(delayed(Duration::from_secs(30 * 60)), minute(4, 14, 32));
    assert_eq!(delayed(Duration::from_secs(41)), minute(4, 14, 3));
    assert_eq!(
        delayed(Duration::from_secs(40)),
        minute(4, 14, 2),
        "a sum on the minute stays"
    );
    assert_eq!(delayed(Duration::from_secs(3 * 86_400)), minute(7, 14, 2));
    assert_eq!(
        delayed_instant(
            Duration::from_secs(30 * 60),
            zdt(2026, 11, 4, 14, 0, 0).timestamp()
        )
        .map_err(|error| error.to_string()),
        minute(4, 14, 30),
        "an exact minute stays"
    );
}

#[test]
fn cron_accepts_names_stepped_ranges_and_macros() {
    let wed_0900 = zdt(2026, 6, 24, 9, 0, 0);
    let sat_0900 = zdt(2026, 6, 27, 9, 0, 0);
    let due = |expr: &str, now: &ZonedDateTime| cron(expr).due(before(now, 60), now);
    assert!(due("0 9 * * mon-fri", &wed_0900), "a day-name range");
    assert!(!due("0 9 * * mon-fri", &sat_0900), "off the range");
    assert!(due("0 9 * * WED", &wed_0900), "names are case-insensitive");
    assert!(
        due("0 9 * jan-jul/2 *", &zdt(2026, 7, 1, 9, 0, 0)),
        "a stepped name range"
    );
    assert!(
        !due("0 9 * jan-jul/2 *", &zdt(2026, 6, 1, 9, 0, 0)),
        "off the step"
    );
    assert!(
        due("0 9 1 jul *", &zdt(2026, 7, 1, 9, 0, 0)),
        "a month name"
    );
    assert!(
        due("0-30/10 * * * *", &zdt(2026, 6, 24, 9, 20, 0)),
        "a stepped range"
    );
    assert!(
        !due("0-30/10 * * * *", &zdt(2026, 6, 24, 9, 40, 0)),
        "past the range"
    );
    assert!(
        due("0 9 * * 5-7", &zdt(2026, 6, 28, 9, 0, 0)),
        "7 is Sunday in a range"
    );
    for (macro_, equivalent) in [
        ("@hourly", "0 * * * *"),
        ("@daily", "0 0 * * *"),
        ("@weekly", "0 0 * * 0"),
        ("@monthly", "0 0 1 * *"),
        ("@yearly", "0 0 1 1 *"),
        ("@DAILY", "0 0 * * *"),
    ] {
        let start = zdt(2026, 6, 24, 9, 30, 0);
        assert_eq!(
            cron(macro_).next_after(start.timestamp(), &start),
            cron(equivalent).next_after(start.timestamp(), &start),
            "{macro_}"
        );
        assert_eq!(cron(macro_).describe(), format!("cron `{macro_}`"));
    }
    let sunday = zdt(2026, 6, 28, 0, 0, 0);
    assert!(due("@weekly", &sunday), "weekly fires Sunday 00:00");
}

#[test]
fn cron_refuses_unsupported_forms_and_unknown_tokens() {
    let parse = |expr: &str| parse_schedule("m", &entry(Some(expr))).map(|_| ());
    for (expr, form) in [
        ("0 0 L * *", "L"),
        ("0 0 ? * 1", "?"),
        ("0 0 15W * *", "W"),
        ("0 0 * * 5L", "L"),
        ("0 0 LW * *", "L"),
        ("0 0 lw * *", "L"),
        ("0 0 * * L-3", "L"),
        ("@reboot", "@reboot"),
    ] {
        let error = parse(expr).unwrap_err();
        assert_eq!(
            error,
            ScheduleErr::UnsupportedCron {
                name: "m".to_owned(),
                value: expr.to_owned(),
                form: form.to_owned(),
            },
            "{expr}"
        );
        assert!(error.to_string().contains("not supported"), "{error}");
    }
    for (expr, field, token) in [
        ("60 * * * *", "minute", "60"),
        ("5-1 * * * *", "minute", "5-1"),
        ("*/0 * * * *", "minute", "*/0"),
        ("0 0 * mon *", "month", "mon"),
        ("0 0 * * jan", "day-of-week", "jan"),
        ("5/15 * * * *", "minute", "5/15"),
        ("0 0 * * 1#2", "day-of-week", "1#2"),
        ("0 0 1,,2 * *", "day-of-month", ""),
        ("@annually", "expression", "@annually"),
        ("0 9 * * wednesday", "day-of-week", "wednesday"),
        ("0 9 * july *", "month", "july"),
        ("0 9 * april *", "month", "april"),
    ] {
        let error = parse(expr).unwrap_err();
        assert_eq!(
            error,
            ScheduleErr::BadCronToken {
                name: "m".to_owned(),
                value: expr.to_owned(),
                field,
                token: token.to_owned(),
            },
            "{expr}"
        );
        assert!(error.to_string().contains(&format!("`{token}`")), "{error}");
    }
}

#[test]
fn cron_that_can_never_fire_is_refused_and_a_leap_day_is_found() {
    let parse = |expr: &str| parse_schedule("m", &entry(Some(expr))).map(|_| ());
    for expr in ["0 0 30 2 *", "0 0 31 4,6,9,11 *"] {
        let error = parse(expr).unwrap_err();
        assert_eq!(
            error,
            ScheduleErr::CronNeverFires {
                name: "m".to_owned(),
                value: expr.to_owned()
            }
        );
        assert!(error.to_string().contains("never fires"), "{error}");
    }
    assert!(
        parse("0 0 31 2 1").is_ok(),
        "both day fields fire on the weekday"
    );
    let leap = cron("0 0 29 2 *");
    let next = |now: ZonedDateTime| leap.next_after(now.timestamp(), &now);
    assert_eq!(
        next(zdt(2026, 11, 8, 0, 0, 0)),
        Some(zdt(2028, 2, 29, 0, 0, 0).timestamp())
    );
    assert_eq!(
        next(zdt(2097, 3, 1, 0, 0, 0)),
        Some(zdt(2104, 2, 29, 0, 0, 0).timestamp()),
        "2100 is no leap year"
    );
}

/// A minute walk with the matcher's semantics, as the search ran before it went day by day.
fn brute_force_next(schedule: &Schedule, now: &ZonedDateTime) -> Option<Timestamp> {
    let start = now.timestamp().as_second().div_euclid(60) + 1;
    (0..60 * 24 * 60).find_map(|offset| {
        let at = Timestamp::from_second((start + offset) * 60).ok()?;
        schedule
            .due(
                now.timestamp(),
                &at.to_zoned_datetime(now.time_zone().clone()),
            )
            .then_some(at)
    })
}

#[test]
fn cron_next_after_matches_a_minute_walk_across_zone_shifts() {
    let new_york = "America/New_York";
    for (expr, now) in [
        ("*/15 * * * *", zoned_in("UTC", (2026, 6, 24), (8, 14, 12))),
        // Spring forward: 02:30 does not exist on 2027-03-14.
        ("30 2 * * *", zoned_in(new_york, (2027, 3, 13), (12, 0, 0))),
        // Fall back: 01:00 happens twice on Sunday 2026-11-01.
        ("0 1 * * 0", zoned_in(new_york, (2026, 10, 31), (12, 0, 0))),
        ("0 1 * * 0", zoned_in(new_york, (2026, 11, 1), (1, 30, 0))),
        ("0 0 1 * mon", zoned_in("UTC", (2026, 6, 24), (8, 0, 0))),
    ] {
        let schedule = cron(expr);
        let next = schedule.next_after(now.timestamp(), &now);
        assert_eq!(next, brute_force_next(&schedule, &now), "{expr} from {now}");
        let at = next.expect("an occurrence within 60 days");
        assert!(
            schedule.due(
                now.timestamp(),
                &at.to_zoned_datetime(now.time_zone().clone())
            ),
            "{expr}"
        );
    }
}

fn brute_force_missed(
    spec: &CronSpec,
    floor: Timestamp,
    now: &ZonedDateTime,
    grace: jiff::SignedDuration,
    cap: usize,
) -> MissedSlots {
    let cutoff = now.timestamp() - grace;
    let mut minute = minute_bucket(floor) + 1;
    let mut count = 0;
    loop {
        let Ok(at) = Timestamp::from_second(minute * 60) else {
            break;
        };
        if at >= cutoff {
            break;
        }
        if spec.matches(&at.to_zoned_datetime(now.time_zone().clone())) {
            if count == cap {
                return MissedSlots {
                    count: cap,
                    capped: true,
                };
            }
            count += 1;
        }
        minute += 1;
    }
    MissedSlots {
        count,
        capped: false,
    }
}

#[test]
fn cron_missed_slots_matches_a_minute_walk_across_zone_shifts_and_boundaries() {
    let new_york = "America/New_York";
    let havana = "America/Havana";
    let grace = jiff::SignedDuration::from_mins(2);
    for (expr, floor, now, cap) in [
        (
            "0 * * * *",
            zoned_in("UTC", (2026, 6, 24), (8, 0, 22)),
            zoned_in("UTC", (2026, 6, 24), (11, 2, 1)),
            100,
        ),
        (
            "0 * * * *",
            zoned_in("UTC", (2026, 6, 24), (8, 0, 0)),
            zoned_in("UTC", (2026, 6, 24), (9, 2, 0)),
            100,
        ),
        (
            "0 * * * *",
            zoned_in("UTC", (2026, 6, 24), (8, 0, 0)),
            zoned_in("UTC", (2026, 6, 24), (9, 2, 1)),
            100,
        ),
        (
            "*/15 * * * *",
            zoned_in("UTC", (2026, 6, 24), (8, 14, 12)),
            zoned_in("UTC", (2026, 6, 24), (10, 17, 1)),
            100,
        ),
        (
            "30 2 * * *",
            zoned_in(new_york, (2027, 3, 13), (12, 0, 0)),
            zoned_in(new_york, (2027, 3, 15), (12, 0, 0)),
            100,
        ),
        (
            "0 1 * * 0",
            zoned_in(new_york, (2026, 10, 31), (12, 0, 0)),
            zoned_in(new_york, (2026, 11, 1), (4, 0, 0)),
            100,
        ),
        (
            "0 0 * * *",
            zoned_in(havana, (2026, 3, 7), (12, 0, 0)),
            zoned_in(havana, (2026, 3, 10), (12, 0, 0)),
            100,
        ),
        (
            "0 0 * * *",
            zoned_in(havana, (2026, 10, 31), (12, 0, 0)),
            zoned_in(havana, (2026, 11, 3), (12, 0, 0)),
            100,
        ),
        (
            "* * * * *",
            zoned_in("UTC", (2026, 6, 24), (0, 0, 0)),
            zoned_in("UTC", (2026, 6, 24), (0, 12, 1)),
            10,
        ),
        (
            "* * * * *",
            zoned_in("UTC", (2026, 6, 24), (0, 0, 0)),
            zoned_in("UTC", (2026, 6, 24), (0, 13, 1)),
            10,
        ),
        (
            "0 * * * *",
            zoned_in("UTC", (2026, 6, 20), (0, 0, 0)),
            zoned_in("UTC", (2026, 6, 25), (3, 5, 0)),
            10_000,
        ),
    ] {
        let Schedule::Cron(spec) = cron(expr) else {
            panic!("cron");
        };
        let expected = brute_force_missed(&spec, floor.timestamp(), &now, grace, cap);
        let actual = spec.missed_slots(floor.timestamp(), &now, grace, cap);
        assert_eq!(actual, expected, "{expr} from {floor} to {now} cap={cap}");
    }

    let Schedule::Cron(leap) = cron("0 0 29 2 *") else {
        panic!("cron");
    };
    assert_eq!(
        leap.missed_slots(
            zoned_in("UTC", (2027, 1, 1), (0, 0, 0)).timestamp(),
            &zoned_in("UTC", (2028, 3, 1), (0, 0, 0)),
            grace,
            100,
        ),
        MissedSlots {
            count: 1,
            capped: false,
        }
    );
}

/// A store holding one agent's swap: launch `launch_a` registered as `s1`,
/// then swapped to a replacement registered as `s2` at epoch 1.
pub(super) fn swapped_store(dir: &std::path::Path) -> (crate::StatePaths, crate::Store) {
    swapped_store_with(dir, |_| {})
}

/// [`swapped_store`], calling `at` once `launch_a` starts (`"starting"`), once `launch_a`
/// binds (`"fresh"`), once `s1` registers (`"registered"`), and once the replacement binds,
/// still provisional (`"bound"`).
pub(super) fn swapped_store_with(
    dir: &std::path::Path,
    mut at: impl FnMut(&str),
) -> (crate::StatePaths, crate::Store) {
    use crate::store::writer::{AgentLaunchName, AgentLaunchRequest, AgentLaunchScope};
    let paths = crate::StatePaths::for_project_root(dir).unwrap();
    let store = crate::Store::open(
        paths.clone(),
        crate::RuntimePaths::for_state(&paths).unwrap(),
    )
    .unwrap();
    let resolved = crate::workspace::WorkspaceResolver::resolve(dir, None).unwrap();
    crate::workspace::record::write(
        &paths,
        &crate::workspace::record::WorkspaceRecord::from_resolved(&resolved),
    )
    .unwrap();
    let kind = crate::ids::AgentKind::new_unchecked("claude");
    let request = |id: &str, name| AgentLaunchRequest {
        login: crate::store::writer::LaunchLogin::RoomDefault,
        kind: kind.clone(),
        agent_id: id.into(),
        name,
        launch: Default::default(),
        run_id: None,
        prompt: None,
    };
    let scope = AgentLaunchScope {
        session_name: "session".into(),
        cwd: dir.into(),
        branch: None,
        description: None,
    };
    let register = |session: &str, epoch: u32| {
        let mut registered = crate::agents::AgentLifecycleObservation::new(
            Some(session.into()),
            crate::agents::LifecycleSignal::Registered,
        );
        registered.agent_name = Some("coder".into());
        registered.launch_id = Some("launch_a".into());
        registered.launch.epoch = (epoch > 0).then_some(epoch);
        store
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: "session",
                agent_kind: kind.clone(),
                event_name: "fixture",
                observation: &registered,
                spawned_subagents: &[],
            })
            .unwrap();
    };
    let row = |id: &str| {
        let rows = store.audit_rows().unwrap();
        rows.iter()
            .find(|agent| agent.agent_id == id)
            .cloned()
            .unwrap()
    };
    let pane = |raw| crate::ids::PaneId::parse(raw).unwrap();
    let first = store
        .begin_agent_launch_batch(
            &[request(
                "launch_a",
                AgentLaunchName::Explicit("coder".into()),
            )],
            scope.clone(),
        )
        .unwrap();
    at("starting");
    store
        .bind_agent_launch(
            first.single_identity().unwrap(),
            "session",
            dir,
            &pane("tmux:%1"),
            None,
        )
        .unwrap();
    at("fresh");
    register("s1", 0);
    at("registered");
    let swap = store
        .begin_agent_swap(
            &row("s1"),
            &request("launch_b", AgentLaunchName::Mint),
            scope,
        )
        .unwrap();
    store
        .bind_agent_launch(
            swap.single_identity().unwrap(),
            "session",
            dir,
            &pane("tmux:%2"),
            None,
        )
        .unwrap();
    at("bound");
    register("s2", 1);
    assert_eq!(row("s2").launch_id.as_deref(), Some("launch_a"));
    (paths, store)
}

#[test]
fn an_each_worktree_row_that_fires_once_is_refused_with_the_fix() {
    let entry: TaskEntry =
        toml::from_str("args=['true']\ntimeout='1m'\neach-worktree=true\nwhen=['pr=merged']")
            .unwrap();
    let error = TaskAction::from_entry("yagni", &entry).unwrap_err();
    assert_eq!(
        error,
        TaskActionErr::OneShotFanOut {
            name: "yagni".to_owned()
        }
    );
    assert_eq!(
        error.to_string(),
        "loop task `yagni` sets `each-worktree` on a trigger that fires once, which would remove \
         the task after its first checkout; set `repeat = true` beside `when`, or fire on `cron`"
    );
    for fields in ["when=['pr=merged']\nrepeat=true", "cron='0 * * * *'"] {
        let entry: TaskEntry = toml::from_str(&format!(
            "args=['true']\ntimeout='1m'\neach-worktree=true\n{fields}"
        ))
        .unwrap();
        assert!(
            TaskAction::from_entry("yagni", &entry).is_ok(),
            "{fields} repeats"
        );
    }
}

#[test]
fn loop_fire_argv_reaches_cli_agent_and_team_launch_rows() {
    let agent_entry = TaskEntry {
        kind: Some(LaunchKind::Agent),
        target: Some("coder".into()),
        worktree: Some("feat".into()),
        args: vec![
            "ship".into(),
            "--harness".into(),
            "claude".into(),
            "--tier".into(),
            "senior".into(),
            "--effort".into(),
            "high".into(),
            "--account".into(),
            "work".into(),
            "--isolation".into(),
            "sandbox".into(),
            "--fast".into(),
        ],
        ..TaskEntry::default()
    };
    let TaskAction::Launch(agent_launch) = TaskAction::from_entry("nightly", &agent_entry).unwrap()
    else {
        panic!("expected agent launch action");
    };
    assert_eq!(
        agent_launch.argv(),
        [
            "agents",
            "coder",
            "-w",
            "feat",
            "ship",
            "--harness",
            "claude",
            "--tier",
            "senior",
            "--effort",
            "high",
            "--account",
            "work",
            "--isolation",
            "sandbox",
            "--fast",
        ]
    );

    let team_entry = TaskEntry {
        kind: Some(LaunchKind::Team),
        target: Some("forge".into()),
        worktree: Some("feat".into()),
        args: vec!["--isolation".into(), "scoped".into()],
        ..TaskEntry::default()
    };
    let TaskAction::Launch(team_launch) = TaskAction::from_entry("nightly", &team_entry).unwrap()
    else {
        panic!("expected team launch action");
    };
    assert_eq!(
        team_launch.argv(),
        [
            "teams",
            "launch",
            "forge",
            "-w",
            "feat",
            "--isolation",
            "scoped"
        ]
    );
}

#[test]
fn cron_human_description_and_slot_unit_derive_from_parsed_sets() {
    let cases = [
        ("* * * * *", "every minute", None),
        ("*/1 * * * *", "every minute", None),
        ("*/5 * * * *", "every 5m", None),
        ("0-59/5 * * * *", "every 5m", None),
        ("0,30 * * * *", "every 30m", None),
        ("*/7 * * * *", "cron `*/7 * * * *`", None),
        ("5-59/5 * * * *", "cron `5-59/5 * * * *`", None),
        ("0,5,10 * * * *", "cron `0,5,10 * * * *`", None),
        ("0 * * * *", "hourly", Some("hourly")),
        ("@hourly", "hourly", Some("hourly")),
        ("0 */1 * * *", "hourly", Some("hourly")),
        ("17 * * * *", "hourly at :17", Some("hourly")),
        ("0 */4 * * *", "every 4h", None),
        ("0 0,4,8,12,16,20 * * *", "every 4h", None),
        ("0 */5 * * *", "cron `0 */5 * * *`", None),
        ("0 0 * * *", "daily", Some("daily")),
        ("@daily", "daily", Some("daily")),
        ("0 9 * * *", "daily at 09:00", Some("daily")),
        ("30 9 * * *", "daily at 09:30", Some("daily")),
        ("0 0 1-31 * 0", "daily", Some("daily")),
        ("0 9 * * 1-5", "cron `0 9 * * 1-5`", None),
        ("@weekly", "cron `@weekly`", None),
        ("@monthly", "cron `@monthly`", None),
        ("@yearly", "cron `@yearly`", None),
    ];
    for (expr, expected_human, expected_unit) in cases {
        let parsed = parse_schedule("job", &entry(Some(expr))).unwrap();
        assert_eq!(parsed.describe(), format!("cron `{expr}`"), "{expr}");
        assert_eq!(parsed.human_describe(), expected_human, "{expr}");
        assert_eq!(parsed.slot_unit(), expected_unit, "{expr}");
    }
}
