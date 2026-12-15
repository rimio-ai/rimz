use super::*;
use unicode_width::UnicodeWidthStr;

fn start(hold: rimz::ids::HoldKind, since_ms: i64, reason: &str) -> CapacityStart {
    CapacityStart {
        checkout: "/repo".into(),
        wait: CapacityWaitView {
            since: Timestamp::from_millisecond(since_ms).unwrap(),
            gives_up_at: None,
            reason: reason.into(),
            hold: Some(hold),
        },
    }
}

#[test]
fn held_starts_have_their_own_table_without_moving_the_task() {
    let now = Timestamp::from_second(100_000).unwrap();
    let mut task = TaskRow::rowless("triage".into(), InProgress::Locked(None), None);
    task.section = Section::Routine;
    task.in_progress = None;
    task.state = TaskState::Live;
    task.worktree = Some("fold-rule".into());
    task.worktree_here = true;
    task.capacity = vec![start(
        rimz::ids::HoldKind::Queue,
        99_760_000,
        "queued: 1 start ahead",
    )];
    let room = Room {
        root: "/repo".into(),
        open: true,
        here: true,
        spend_today_usd: 0.0,
        tasks: vec![task],
        retired: Vec::new(),
    };
    let mut model = ListModel {
        rooms: vec![room],
        caller_root: None,
        now,
        warnings: Vec::new(),
        timer_active: false,
    };
    for (bounded, running) in [(false, false), (true, false), (false, true)] {
        let task = &mut model.rooms[0].tasks[0];
        task.capacity[0].wait.gives_up_at =
            bounded.then(|| Timestamp::from_millisecond(101_000_000).unwrap());
        if running {
            task.in_progress = Some(InProgress::Locked(None));
            task.state = TaskState::Running;
        }
        let mut output = Vec::new();
        text::write(
            &mut output,
            &model,
            &[&model.rooms[0]],
            false,
            None,
            None,
            None,
        )
        .unwrap();
        let output =
            anstream::adapter::strip_str(std::str::from_utf8(&output).unwrap()).to_string();
        assert!(
            output.contains("HELD  starts waiting for capacity, retrying on their own"),
            "{output}"
        );
        assert!(
            output.contains("queued: 1 start ahead") && output.contains("4m"),
            "{output}"
        );
        assert_eq!(
            output.matches("fold-rule (here)").count(),
            2,
            "HELD names the task's worktree as ROUTINE does: {output}"
        );
        assert!(
            output.matches("○ 1 held").count() == 1 && output.contains("ROUTINE"),
            "the count shows once, in NEXT or beside a running state: {output}"
        );
        assert!(!output.contains("NEEDS YOU"), "{output}");
        assert_eq!(output.contains("GIVES UP"), bounded, "{output}");
        assert_eq!(
            serde_json::to_value(&model.rooms[0].tasks[0]).unwrap()["section"],
            "routine"
        );
    }
}

#[test]
fn needs_a_fix_starts_use_the_oldest_reason_for_attention() {
    let mut row = TaskRow::rowless("triage".into(), InProgress::Locked(None), None);
    row.capacity = vec![
        start(rimz::ids::HoldKind::Queue, 1, "queued: 1 start ahead"),
        start(rimz::ids::HoldKind::Disk, 3, "later disk"),
        start(
            rimz::ids::HoldKind::Store,
            2,
            "cannot count open agents: broken",
        ),
    ];
    let (kind, reason) = attention(&row, 0);
    assert!(
        kind == Some(Attention::Held),
        "a needs-a-fix start must raise attention"
    );
    assert_eq!(reason, "cannot count open agents: broken");
    row.capacity.truncate(1);
    let (kind, reason) = attention(&row, 0);
    assert!(kind.is_none() && reason.is_empty());
}

#[test]
fn capacity_json_retains_the_typed_hold_and_omits_unknown() {
    let mut view = start(rimz::ids::HoldKind::Disk, 0, "free disk low").wait;
    assert_eq!(serde_json::to_value(&view).unwrap()["hold"], "disk");
    view.hold = None;
    assert!(serde_json::to_value(&view).unwrap().get("hold").is_none());
}

/// Every mark that holds its checkout counts, an open fire with no run yet included; a fire
/// that failed releases its checkout and is not counted.
#[test]
fn launched_counts_cover_the_marks_holding_a_checkout() {
    use rimz::harness::schedule::task_record::{Binding, FireMark, Scope, TaskRecord};
    use rimz::ids::{FireId, TaskId};
    let at = Timestamp::from_second(100).unwrap();
    let mark = |run: Option<rimz::ids::WorkflowRunId>, result: Option<LoopRunResult>| FireMark {
        fire: FireId::new(&TaskId::new()),
        at,
        booked_by: Vec::new(),
        on: None,
        report: None,
        once: true,
        run,
        scope: rimz::harness::schedule::task_record::ScopeKind::Worktree,
        result,
        kind: None,
        target: None,
        manual: false,
        opener: None,
        child: None,
    };
    let record = TaskRecord {
        binding: Binding {
            scope: Scope::Machine,
            name: "review".into(),
        },
        retired_at: None,
        arming: None,
        strikes: 0,
        counted: Vec::new(),
        scheduled: BTreeMap::new(),
        quiet: None,
        marks: BTreeMap::from([
            (PathBuf::from("/repo/open"), mark(None, None)),
            (
                PathBuf::from("/repo/one"),
                mark(
                    Some(rimz::ids::WorkflowRunId::new()),
                    Some(LoopRunResult::Completed),
                ),
            ),
            (
                PathBuf::from("/repo/two"),
                mark(Some(rimz::ids::WorkflowRunId::new()), None),
            ),
            (
                PathBuf::from("/repo/failed"),
                mark(
                    Some(rimz::ids::WorkflowRunId::new()),
                    Some(LoopRunResult::Failed),
                ),
            ),
        ]),
        condition_latches: BTreeMap::new(),
    };
    let mut entry = TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        once_per_checkout: Some(true),
        when: Some(vec!["pr=open".into()]),
        each_worktree: true,
        ..TaskEntry::default()
    };
    assert_eq!(launched_count(&entry, Some(&record)), 3);
    assert_eq!(launched_count(&entry, None), 0);
    entry.once_per_checkout = None;
    assert_eq!(launched_count(&entry, Some(&record)), 0);
}

#[test]
fn workflow_run_json_includes_only_nonempty_detail() {
    let mut row = WorkflowRunRow {
        id: rimz::ids::WorkflowRunId::new(),
        checkout: "/repo".into(),
        state: "running",
        step: "step 2".into(),
        since: Timestamp::from_second(100).unwrap(),
        reason: Some("asking"),
        text: Some("review the probe".into()),
        detail: "1 open step(s) · started 1m ago".into(),
        terminal_at: None,
        live: true,
        target: None,
        command: None,
    };
    assert_eq!(
        serde_json::to_value(&row).unwrap()["detail"],
        "1 open step(s) · started 1m ago"
    );
    row.detail.clear();
    assert!(serde_json::to_value(&row).unwrap().get("detail").is_none());
}

#[test]
fn done_keeps_running_rows_above_the_finished_cut() {
    let now = Timestamp::from_second(1_000).unwrap();
    let mut tasks = Vec::new();
    for i in 0..7 {
        let mut row = TaskRow::rowless(format!("running-{i}"), InProgress::Locked(None), None);
        row.section = Section::Done;
        tasks.push(row);
    }
    let room = Room {
        root: "/repo".into(),
        open: true,
        here: true,
        spend_today_usd: 0.0,
        tasks,
        retired: (0..6)
            .map(|i| Retired {
                name: format!("finished-{i}"),
                at: now,
                result: LoopRunResult::Completed,
                checkout: None,
                worktree_here: false,
            })
            .collect(),
    };
    let model = ListModel {
        rooms: vec![room],
        caller_root: Some("/repo".into()),
        now,
        warnings: Vec::new(),
        timer_active: false,
    };
    let mut out = Vec::new();
    text::write(
        &mut out,
        &model,
        &[&model.rooms[0]],
        false,
        None,
        None,
        None,
    )
    .unwrap();
    let rendered = String::from_utf8(out).unwrap();
    for i in 0..7 {
        assert!(rendered.contains(&format!("running-{i}")), "{rendered}");
    }
    assert_eq!(rendered.matches("finished-").count(), 5, "{rendered}");
    assert!(rendered.contains("(and 1 older · --all)"), "{rendered}");
}

#[test]
fn expanded_wake_ups_drop_the_unfold_hint() {
    let now = Timestamp::from_second(1_000).unwrap();
    let mut row = TaskRow::rowless("wake".into(), InProgress::Locked(None), None);
    row.kind = TaskKind::WakeUp;
    row.section = Section::WakeUps;
    let model = ListModel {
        rooms: vec![Room {
            root: "/repo".into(),
            open: true,
            here: true,
            spend_today_usd: 0.0,
            tasks: vec![row],
            retired: Vec::new(),
        }],
        caller_root: Some("/repo".into()),
        now,
        warnings: Vec::new(),
        timer_active: false,
    };
    for all in [false, true] {
        let mut out = Vec::new();
        text::write(&mut out, &model, &[&model.rooms[0]], all, None, None, None).unwrap();
        let rendered = String::from_utf8(out).unwrap();
        assert_eq!(
            rendered.contains("rimz loop list --all"),
            !all,
            "{rendered}"
        );
    }
}

#[test]
fn here_marks_only_rows_that_name_a_worktree() {
    let mut bound = TaskRow::rowless("bound".into(), InProgress::Locked(None), None);
    bound.worktree = Some("card-ux".into());
    let mut unbound = TaskRow::rowless("unbound".into(), InProgress::Locked(None), None);
    unbound.worktree_here = true;
    let mut tasks = vec![bound, unbound];
    for row in &mut tasks {
        row.kind = TaskKind::Routine;
        row.section = Section::Routine;
    }
    let model = ListModel {
        rooms: vec![Room {
            root: "/repo".into(),
            open: true,
            here: true,
            spend_today_usd: 0.0,
            tasks,
            retired: Vec::new(),
        }],
        caller_root: Some("/repo".into()),
        now: Timestamp::from_second(1_000).unwrap(),
        warnings: Vec::new(),
        timer_active: false,
    };
    let mut out = Vec::new();
    text::write(
        &mut out,
        &model,
        &[&model.rooms[0]],
        false,
        None,
        None,
        None,
    )
    .unwrap();
    let rendered = String::from_utf8(out).unwrap();
    assert!(rendered.contains("card-ux"), "{rendered}");
    assert!(!rendered.contains("(here)"), "{rendered}");
}

#[test]
fn shared_watch_state_keeps_strike_disabled_reason_out_of_next() {
    let now = Timestamp::from_second(1_000).unwrap();
    let mut row = TaskRow::rowless("struck".into(), InProgress::Locked(None), None);
    row.state = TaskState::Off;
    row.attention = Some(Attention::Strikes);
    row.reason = "disabled after 3 strikes".into();
    row.timing = Some(schedule::TaskTiming::evaluate(
        &schedule::parse_trigger(
            "struck",
            &TaskEntry {
                cron: Some("0 * * * *".into()),
                ..TaskEntry::default()
            },
        ),
        TaskSource::Config,
        None,
        None,
        Some(&Arming {
            enabled: false,
            at: None,
            pause_until: None,
            strikes: Some(3),
        }),
        &now.to_zoned_datetime(jiff::tz::TimeZone::UTC),
    ));
    assert_eq!(row.state_text(now), "off");
}

#[test]
fn needs_you_lists_asking_runs_under_a_stronger_attention() {
    let now = Timestamp::from_second(1_000).unwrap();
    let mut row = TaskRow::rowless("babysit".into(), InProgress::Locked(None), None);
    row.section = Section::NeedsYou;
    row.attention = Some(Attention::Strikes);
    row.reason = "disabled after 3 strikes".into();
    let run = || WorkflowRunRow {
        id: rimz::ids::WorkflowRunId::new(),
        checkout: "/repo-worktrees/probe".into(),
        state: "running",
        step: "step 2".into(),
        since: now,
        reason: Some("asking"),
        text: Some("review the probe 界 ".repeat(8)),
        detail: String::new(),
        terminal_at: None,
        live: true,
        target: None,
        command: None,
    };
    row.workflow_runs = vec![run()];
    let struck = row.workflow_runs[0].id.to_string();
    row.head = "every 5m".into();
    row.continuation = "each worktree".into();
    let mut parked = TaskRow::rowless("parked".into(), InProgress::Locked(None), None);
    parked.head = "every 5m".into();
    parked.attach_workflow_runs(vec![run()], now);
    let model = ListModel {
        rooms: vec![Room {
            root: "/repo".into(),
            open: true,
            here: true,
            spend_today_usd: 0.0,
            tasks: vec![row, parked],
            retired: Vec::new(),
        }],
        caller_root: Some("/repo".into()),
        now,
        warnings: Vec::new(),
        timer_active: false,
    };
    let mut out = Vec::new();
    text::write(
        &mut out,
        &model,
        &[&model.rooms[0]],
        false,
        None,
        None,
        None,
    )
    .unwrap();
    let rendered = String::from_utf8(out).unwrap();
    assert!(
        rendered.contains(&format!("  {struck} step 2 asking: review the probe")),
        "{rendered}"
    );
    let mut out = Vec::new();
    text::write(
        &mut out,
        &model,
        &[&model.rooms[0]],
        false,
        Some(60),
        None,
        None,
    )
    .unwrap();
    let rendered = String::from_utf8(out).unwrap();
    let rendered = anstream::adapter::strip_str(&rendered).to_string();
    assert!(
        rendered.lines().all(|line| line.width() <= 60),
        "{rendered}"
    );
    let summary = rendered
        .lines()
        .find(|line| line.contains("1 run(s) waiting on you:"))
        .unwrap();
    assert!(summary.ends_with("… 0s"), "{rendered}");
}

#[test]
fn needs_you_prints_each_of_two_asking_summaries_once_with_their_age() {
    let now = Timestamp::from_second(1_000).unwrap();
    let rows = ["first", "second"].map(|lane| WorkflowRunRow {
        id: rimz::ids::WorkflowRunId::new(),
        checkout: format!("/repo/{lane}").into(),
        state: "running",
        step: "step 2".into(),
        since: Timestamp::from_second(880).unwrap(),
        reason: Some("asking"),
        text: Some("review this 界 ".repeat(8)),
        detail: String::new(),
        terminal_at: None,
        live: true,
        target: None,
        command: None,
    });
    let ids = rows.each_ref().map(|row| row.id.to_string());
    let mut row = TaskRow::rowless("babysit".into(), InProgress::Locked(None), None);
    row.attach_workflow_runs(rows.into(), now);
    let room = Room {
        root: "/repo".into(),
        open: true,
        here: true,
        spend_today_usd: 0.0,
        tasks: vec![row],
        retired: Vec::new(),
    };
    let model = ListModel {
        rooms: vec![room],
        caller_root: Some("/repo".into()),
        now,
        warnings: Vec::new(),
        timer_active: false,
    };
    let mut out = Vec::new();
    text::write(
        &mut out,
        &model,
        &[&model.rooms[0]],
        false,
        None,
        None,
        None,
    )
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    for id in &ids {
        let summary = format!(
            "{id} step 2 asking: {} 2m",
            "review this 界 ".repeat(8).trim_end()
        );
        assert_eq!(text.matches(&summary).count(), 1, "{text}");
    }
    let original = serde_json::to_value(&model.rooms).unwrap();
    let mut out = Vec::new();
    text::write(
        &mut out,
        &model,
        &[&model.rooms[0]],
        false,
        Some(60),
        None,
        None,
    )
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    let text = anstream::adapter::strip_str(&text).to_string();
    assert!(text.lines().all(|line| line.width() <= 60), "{text}");
    let summaries = text
        .lines()
        .filter(|line| line.contains("2m"))
        .collect::<Vec<_>>();
    assert_eq!(summaries.len(), 2, "{text}");
    assert!(summaries.iter().all(|line| line.contains("… 2m")), "{text}");
    assert_eq!(serde_json::to_value(&model.rooms).unwrap(), original);
}

#[test]
fn row_colors_follow_state_not_name_or_trigger_prefixes() {
    let now = Timestamp::from_second(1_000).unwrap();
    let tasks = [
        ("office-sync", LoopRunResult::Completed),
        ("✓sync", LoopRunResult::Failed),
    ]
    .map(|(name, result)| {
        let record = LoopRunRecord::new(name, result, run_log::LoopRunMode::Manual, 0);
        let mut row = TaskRow::rowless(name.into(), InProgress::Locked(None), None);
        row.state = TaskState::Live;
        row.kind = TaskKind::Routine;
        row.section = Section::Routine;
        row.in_progress = None;
        row.head = "off branch=main".into();
        row.last = Some(LastRun {
            at: now,
            result,
            ok: result == LoopRunResult::Completed,
            streak: 1,
            record,
        });
        row
    });
    let model = ListModel {
        rooms: vec![Room {
            root: "/repo".into(),
            open: true,
            here: true,
            spend_today_usd: 0.0,
            tasks: tasks.into(),
            retired: Vec::new(),
        }],
        caller_root: Some("/repo".into()),
        now,
        warnings: Vec::new(),
        timer_active: false,
    };
    let mut out = Vec::new();
    text::write(&mut out, &model, &[&model.rooms[0]], true, None, None, None).unwrap();
    let rendered = String::from_utf8(out).unwrap();
    for name in ["office-sync", "✓sync", "off branch=main"] {
        assert!(
            rendered.contains(&ui::paint(ui::palette::body(), name)),
            "{rendered:?}"
        );
    }
    for (last, role) in [
        ("✓ 0s ago", ui::status::StateRole::Success),
        ("✗ failed 0s ago", ui::status::StateRole::Failed),
    ] {
        assert!(
            rendered.contains(&ui::paint(ui::status::role(role), last)),
            "{rendered:?}"
        );
    }
}

#[test]
fn trigger_wrap_preserves_modifiers_and_prioritizes_boundaries() {
    let text = "on ci.failed · branch=main · gate docs";
    let lines = wrap_trigger(text, 24);
    assert_eq!(lines, ["on ci.failed", "· branch=main", "· gate docs"]);
    let condition = "when pr=open && team.stage=Done && ci=passed";
    let lines = wrap_trigger(condition, 24);
    assert_eq!(
        lines,
        ["when pr=open", "&& team.stage=Done", "&& ci=passed"]
    );
    let unicode = "on command exit · réviser les changements";
    let lines = wrap_trigger(unicode, 24);
    assert!(lines.iter().all(|line| line.width() <= 24));
    assert_eq!(lines.join(" "), unicode);

    let rows = [
        (
            vec![
                "dependabot-repair".into(),
                "every 1h · next in 5m".into(),
                "run check".into(),
                "✓ 53m ago · 143 in a row".into(),
            ],
            String::new(),
            ui::status::role(ui::status::StateRole::Success),
        ),
        (
            vec![
                "triage".into(),
                condition.into(),
                "start yagni,reflect-notes".into(),
                "✓ 30m ago · 15 worktrees".into(),
            ],
            "for 3m · each worktree".into(),
            ui::status::role(ui::status::StateRole::Success),
        ),
    ];
    let mut terminal = Vec::new();
    text::write_table(
        &mut terminal,
        &["NAME", "TRIGGER", "ACTION", "LAST"],
        &rows,
        1,
        3,
        Some(100),
    )
    .unwrap();
    let terminal = String::from_utf8(terminal).unwrap();
    let terminal = anstream::adapter::strip_str(&terminal).to_string();
    assert!(
        terminal.lines().all(|line| line.width() <= 100),
        "{terminal}"
    );
    let mut piped = Vec::new();
    text::write_table(
        &mut piped,
        &["NAME", "TRIGGER", "ACTION", "LAST"],
        &rows,
        1,
        3,
        None,
    )
    .unwrap();
    let piped = String::from_utf8(piped).unwrap();
    assert_eq!(piped.lines().count(), 4, "{piped}");
    assert!(piped.contains(condition));

    let worktrees = [
        (
            vec![
                "hermetic-fixtures".into(),
                "on ci.failed".into(),
                "@coder".into(),
                "never fired".into(),
                "↳ team recon".into(),
            ],
            String::new(),
            ui::palette::body(),
        ),
        (
            vec![
                "codex-spend".into(),
                "on ci.failed pr.{conflicted,dequeued,merged}".into(),
                "@sweeper".into(),
                "heard ci.passed 49m ago".into(),
                "↳ sweep".into(),
            ],
            String::new(),
            ui::palette::body(),
        ),
        (
            vec![
                "observe-flaps".into(),
                "on command exit".into(),
                "@simple-keystone".into(),
                "watching 12m".into(),
                "wait-trusty-store".into(),
            ],
            String::new(),
            ui::palette::body(),
        ),
    ];
    for width in [100, 107, 120] {
        let mut terminal = Vec::new();
        text::write_table(
            &mut terminal,
            &["WORKTREE", "TRIGGER", "WAKES", "LAST", "NAME"],
            &worktrees,
            1,
            3,
            Some(width),
        )
        .unwrap();
        let terminal = String::from_utf8(terminal).unwrap();
        let terminal = anstream::adapter::strip_str(&terminal).to_string();
        assert!(
            terminal.lines().all(|line| line.width() <= width.max(107)),
            "{terminal}"
        );
    }
}

#[test]
fn closed_room_forge_notice_renders_per_task_without_changing_json_or_heading() {
    let now = Timestamp::from_second(1_000).unwrap();
    let zoned = now.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let state = StatePaths::for_project_root_under(&repo, &dir.path().join("home")).unwrap();
    let entry_with = |mut entry: TaskEntry| {
        entry.root = repo.clone();
        entry.args = vec!["true".into()];
        entry.timeout = Some("1m".into());
        entry
    };
    let seeded = rimz::config::Tasks(BTreeMap::from([
        (
            "blocked-pr".into(),
            entry_with(TaskEntry {
                when: Some(vec!["pr=open".into()]),
                repeat: true,
                ..TaskEntry::default()
            }),
        ),
        (
            "sweep".into(),
            entry_with(TaskEntry {
                when: Some(vec!["pr=merged".into()]),
                hold: Some("3m".into()),
                repeat: true,
                each_worktree: true,
                ..TaskEntry::default()
            }),
        ),
        (
            "stage".into(),
            entry_with(TaskEntry {
                when: Some(vec!["team.stage=Done".into()]),
                repeat: true,
                ..TaskEntry::default()
            }),
        ),
        (
            "clock".into(),
            entry_with(TaskEntry {
                cron: Some("0 * * * *".into()),
                ..TaskEntry::default()
            }),
        ),
        (
            "ci-once".into(),
            entry_with(TaskEntry {
                when: Some(vec!["ci=passed".into()]),
                ..TaskEntry::default()
            }),
        ),
    ]));
    let instances_path = state.root.join("records/loop-instances.json");
    std::fs::create_dir_all(instances_path.parent().unwrap()).unwrap();
    std::fs::write(&instances_path, serde_json::to_vec(&seeded).unwrap()).unwrap();
    let catalog = TaskCatalog::load_room_lenient(&repo, &state);
    let make_row = |name: &str, section: Section, head: &str, continuation: &str| {
        let task = catalog.visible().get(name).expect("seeded task").clone();
        let mut row = TaskRow::rowless(name.into(), InProgress::Locked(None), None);
        row.section = section;
        row.state = TaskState::Live;
        row.in_progress = None;
        row.head = head.into();
        row.continuation = continuation.into();
        row.trigger = if continuation.is_empty() {
            head.into()
        } else {
            format!("{head} · {continuation}")
        };
        row.timing = Some(schedule::TaskTiming::evaluate(
            task.trigger(),
            task.source(),
            task.held(),
            None,
            None,
            &zoned,
        ));
        row.task = Some(task);
        row
    };

    let mut blocked = make_row("blocked-pr", Section::NeedsYou, "when pr=open", "");
    blocked.attention = Some(Attention::Blocked);
    blocked.reason = "repo config not trusted".into();

    let fanout_pr = make_row(
        "sweep",
        Section::Routine,
        "when pr=merged",
        "for 3m · each worktree",
    );
    let stage = make_row("stage", Section::Routine, "when team.stage=Done", "");
    let clock = make_row("clock", Section::Routine, "every hour", "");
    let waiting_ci = make_row("ci-once", Section::Waiting, "when ci=passed", "");

    let mut model = ListModel {
        rooms: vec![Room {
            root: "/repo".into(),
            open: false,
            here: true,
            spend_today_usd: 0.0,
            tasks: vec![blocked, fanout_pr, stage, clock, waiting_ci],
            retired: Vec::new(),
        }],
        caller_root: Some("/repo".into()),
        now,
        warnings: Vec::new(),
        timer_active: false,
    };

    let hint =
        "ci and pr readings come from the room's sidebar; the loop timer alone never sees them";
    let mut out = Vec::new();
    text::write(
        &mut out,
        &model,
        &[&model.rooms[0]],
        false,
        None,
        None,
        None,
    )
    .unwrap();
    let rendered = anstream::adapter::strip_str(std::str::from_utf8(&out).unwrap()).to_string();
    assert_eq!(
        rendered.matches(hint).count(),
        3,
        "expected one hint per forge task (needs_you, routine fan-out, waiting): {rendered}"
    );
    assert!(
        rendered
            .lines()
            .any(|line| line.trim() == "for 3m · each worktree"),
        "existing continuation line must stay intact: {rendered}"
    );
    assert!(
        rendered.contains(
            "clocks and CI/PR signals wait until `rimz start` (or `rimz loop timer install` for clocks)"
        ),
        "closed-room heading stays untouched: {rendered}"
    );

    // Narrow width keeps every table line (below the untouched room heading) within bounds.
    let mut narrow = Vec::new();
    text::write(
        &mut narrow,
        &model,
        &[&model.rooms[0]],
        false,
        Some(72),
        None,
        None,
    )
    .unwrap();
    let narrow = anstream::adapter::strip_str(std::str::from_utf8(&narrow).unwrap()).to_string();
    assert!(
        narrow.lines().skip(1).all(|line| line.width() <= 72),
        "{narrow}"
    );

    // JSON adds no new field and keeps `trigger` untouched.
    let json = serde_json::to_value(&model.rooms[0]).unwrap();
    let sweep = json["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "sweep")
        .unwrap();
    assert_eq!(sweep["trigger"], "when pr=merged · for 3m · each worktree");
    assert!(!sweep.to_string().contains("room's sidebar"), "{sweep}");

    // Open room prints no closed-room hint.
    model.rooms[0].open = true;
    let mut open_out = Vec::new();
    text::write(
        &mut open_out,
        &model,
        &[&model.rooms[0]],
        false,
        None,
        None,
        None,
    )
    .unwrap();
    let open_rendered =
        anstream::adapter::strip_str(std::str::from_utf8(&open_out).unwrap()).to_string();
    assert!(!open_rendered.contains(hint), "{open_rendered}");
}

#[test]
fn closed_room_forge_notice_renders_for_wake_ups_under_all_only() {
    let now = Timestamp::from_second(1_000).unwrap();
    let zoned = now.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let state = StatePaths::for_project_root_under(&repo, &dir.path().join("home")).unwrap();
    let target = || rimz::config::TaskTarget {
        kind: rimz::ids::AgentKind::new_unchecked("claude"),
        session: "sess-1".into(),
        handle: "@coder".into(),
    };
    let wait_meta = || serde_json::from_value(serde_json::json!({ "armed_at": now })).unwrap();
    let seeded = rimz::config::Tasks(BTreeMap::from([
        (
            "ci-wait".into(),
            TaskEntry {
                root: repo.clone(),
                when: Some(vec!["ci=passed".into()]),
                wait: Some(target()),
                wait_meta: Some(wait_meta()),
                ..TaskEntry::default()
            },
        ),
        (
            "stage-wait".into(),
            TaskEntry {
                root: repo.clone(),
                when: Some(vec!["team.stage=Done".into()]),
                wait: Some(target()),
                wait_meta: Some(wait_meta()),
                ..TaskEntry::default()
            },
        ),
        (
            "pr-sub".into(),
            TaskEntry {
                root: repo.clone(),
                team: Some("recon#lane".parse().unwrap()),
                when: Some(vec!["pr=open".into()]),
                wait: Some(target()),
                ..TaskEntry::default()
            },
        ),
        (
            "sig-sub".into(),
            TaskEntry {
                root: repo.clone(),
                team: Some("other#lane".parse().unwrap()),
                signal: Some("ci.failed".into()),
                wait: Some(target()),
                ..TaskEntry::default()
            },
        ),
    ]));
    let instances_path = state.root.join("records/loop-instances.json");
    std::fs::create_dir_all(instances_path.parent().unwrap()).unwrap();
    std::fs::write(&instances_path, serde_json::to_vec(&seeded).unwrap()).unwrap();
    let catalog = TaskCatalog::load_room_lenient(&repo, &state);
    let make_wake = |name: &str, head: &str| {
        let task = catalog.visible().get(name).expect("seeded wake").clone();
        let mut row = TaskRow::rowless(name.into(), InProgress::Locked(None), None);
        row.kind = TaskKind::WakeUp;
        row.section = Section::WakeUps;
        row.state = TaskState::Live;
        row.in_progress = None;
        row.head = head.into();
        row.trigger = head.into();
        row.timing = Some(schedule::TaskTiming::evaluate(
            task.trigger(),
            task.source(),
            task.held(),
            None,
            None,
            &zoned,
        ));
        row.task = Some(task);
        row
    };

    let mut model = ListModel {
        rooms: vec![Room {
            root: repo.clone(),
            open: false,
            here: true,
            spend_today_usd: 0.0,
            tasks: vec![
                make_wake("ci-wait", "when ci=passed"),
                make_wake("stage-wait", "when team.stage=Done"),
                make_wake("pr-sub", "when pr=open"),
                make_wake("sig-sub", "ci.failed"),
            ],
            retired: Vec::new(),
        }],
        caller_root: Some(repo.clone()),
        now,
        warnings: Vec::new(),
        timer_active: false,
    };

    let hint =
        "ci and pr readings come from the room's sidebar; the loop timer alone never sees them";

    let mut folded = Vec::new();
    text::write(
        &mut folded,
        &model,
        &[&model.rooms[0]],
        false,
        None,
        Some(&repo),
        None,
    )
    .unwrap();
    let folded = anstream::adapter::strip_str(std::str::from_utf8(&folded).unwrap()).to_string();
    assert!(
        folded.contains("WAKE-UPS  2 waits · 2 subscriptions · all healthy · rimz loop list --all"),
        "{folded}"
    );
    assert!(!folded.contains(hint), "{folded}");

    let mut expanded = Vec::new();
    text::write(
        &mut expanded,
        &model,
        &[&model.rooms[0]],
        true,
        None,
        Some(&repo),
        None,
    )
    .unwrap();
    let expanded =
        anstream::adapter::strip_str(std::str::from_utf8(&expanded).unwrap()).to_string();
    assert_eq!(
        expanded.matches(hint).count(),
        2,
        "expected one hint under forge self-wait and one under forge subscription:\n{expanded}"
    );
    let lines = expanded.lines().collect::<Vec<_>>();
    let ci_index = lines
        .iter()
        .position(|line| line.contains("ci-wait"))
        .expect("ci-wait row");
    assert_eq!(
        lines.get(ci_index + 1).map(|line| line.trim()),
        Some(hint),
        "hint must sit directly below ci-wait:\n{expanded}"
    );
    let stage_index = lines
        .iter()
        .position(|line| line.contains("stage-wait"))
        .expect("stage-wait row");
    assert_ne!(
        lines.get(stage_index + 1).map(|line| line.trim()),
        Some(hint),
        "non-forge wait must not get hint:\n{expanded}"
    );
    let pr_sub_index = lines
        .iter()
        .position(|line| line.contains("team recon#lane"))
        .expect("pr-sub line");
    assert_eq!(
        lines.get(pr_sub_index + 1).map(|line| line.trim()),
        Some(hint),
        "hint must sit directly below forge subscription:\n{expanded}"
    );
    let sig_sub_index = lines
        .iter()
        .position(|line| line.contains("team other#lane"))
        .expect("sig-sub line");
    assert_ne!(
        lines.get(sig_sub_index + 1).map(|line| line.trim()),
        Some(hint),
        "signal subscription must not get hint:\n{expanded}"
    );

    let json = serde_json::to_value(&model.rooms[0]).unwrap();
    assert!(!json.to_string().contains("room's sidebar"), "{json}");

    let no_room = crate::cli::wake_view::RoomSource {
        runtime: None,
        room_open: false,
        source: None,
    };
    let wakes = model.rooms[0]
        .tasks
        .iter()
        .map(|row| {
            crate::cli::wake_view::WakeRow::new(
                &row.name,
                row.task.as_ref().unwrap().entry(),
                ArmState::Live,
                None,
                None,
                &[],
                &no_room,
                now,
            )
        })
        .collect::<Vec<_>>();
    let mut direct = Vec::new();
    crate::cli::wake_view::write_room(&mut direct, &wakes, None, None, &repo, now, |_| None)
        .unwrap();
    let direct = anstream::adapter::strip_str(std::str::from_utf8(&direct).unwrap()).to_string();
    assert!(!direct.contains(hint), "{direct}");

    model.rooms[0].open = true;
    let mut open_out = Vec::new();
    text::write(
        &mut open_out,
        &model,
        &[&model.rooms[0]],
        true,
        None,
        Some(&repo),
        None,
    )
    .unwrap();
    let open_rendered =
        anstream::adapter::strip_str(std::str::from_utf8(&open_out).unwrap()).to_string();
    assert!(!open_rendered.contains(hint), "{open_rendered}");
}

#[cfg(unix)]
#[test]
fn needs_you_and_held_view_for_unreadable_item_direct_to_fix_readability() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(repo.join(".rimz/workflows/ship")).unwrap();
    std::fs::write(
        repo.join(".rimz/config.toml"),
        "[tasks.audit]\ncron = '0 * * * *'\nkind = 'workflow'\ntarget = 'ship'\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(
        "workflow.toml",
        repo.join(".rimz/workflows/ship/workflow.toml"),
    )
    .unwrap();
    rimz::trust::grant_item(
        &repo,
        &rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "audit"),
    )
    .unwrap();

    let state = StatePaths::for_project_root(&repo).unwrap();
    let catalog = TaskCatalog::load_room_lenient(&repo, &state);
    let task = catalog
        .visible()
        .get("audit")
        .expect("project task")
        .clone();
    let refusal = task.held().expect("blocked by unreadable workflow:ship");
    assert_eq!(refusal.state(), rimz::trust::ItemState::Unreadable);

    let view = HeldTaskView::from(refusal);
    let view_json = serde_json::to_value(&view).unwrap();
    assert!(
        view_json.get("grant_command").is_none(),
        "unreadable held task must omit grant_command: {view_json}"
    );
    assert_eq!(
        view_json["remedy"],
        "fix readability, then run `rimz trust grant workflow:ship`"
    );

    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let mut row = TaskRow::rowless("audit".into(), InProgress::Locked(None), None);
    row.section = Section::NeedsYou;
    row.state = TaskState::Live;
    row.in_progress = None;
    row.attention = Some(Attention::Blocked);
    row.reason = "blocked · reaches workflow:ship unreadable".into();
    row.head = "every hour".into();
    row.task = Some(task);

    let model = ListModel {
        rooms: vec![Room {
            root: repo.clone(),
            open: true,
            here: true,
            spend_today_usd: 0.0,
            tasks: vec![row],
            retired: Vec::new(),
        }],
        caller_root: Some(repo),
        now,
        warnings: Vec::new(),
        timer_active: false,
    };
    let mut out = Vec::new();
    text::write(
        &mut out,
        &model,
        &[&model.rooms[0]],
        false,
        None,
        None,
        None,
    )
    .unwrap();
    let rendered = anstream::adapter::strip_str(std::str::from_utf8(&out).unwrap()).to_string();
    assert!(
        rendered.contains("→ fix readability, then run `rimz trust grant workflow:ship`"),
        "unreadable blocked task must not emit a bare grant hint:\n{rendered}"
    );
}

#[test]
fn loop_list_width_reads_columns_env_without_tty() {
    assert_eq!(list_width(false, Some(72), None), None);
    assert_eq!(list_width(false, Some(72), Some(58)), Some(58));
    assert_eq!(list_width(true, Some(72), Some(58)), Some(72));
    assert_eq!(list_width(true, None, Some(58)), Some(100));

    const REEXEC_ENV: &str = "RIMZ_TEST_LOOP_LIST_WIDTH_ENV";
    const TEST_NAME: &str =
        "cli::loop_cmd::list::tests::loop_list_width_reads_columns_env_without_tty";

    if let Some(expected) = std::env::var_os(REEXEC_ENV) {
        let expected = match expected.to_str().unwrap() {
            "none" => None,
            raw => Some(raw.parse::<usize>().unwrap()),
        };
        assert_eq!(list_width_for_stdout(), expected);
        return;
    }

    for (columns, expected) in [(Some("58"), "58"), (Some("0"), "none"), (None, "none")] {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(REEXEC_ENV, expected)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        match columns {
            Some(value) => {
                command.env("COLUMNS", value);
            }
            None => {
                command.env_remove("COLUMNS");
            }
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "COLUMNS={columns:?} expected {expected}: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
