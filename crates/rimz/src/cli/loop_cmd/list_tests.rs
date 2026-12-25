use super::*;
use rimz::harness::schedule::attention::{NoRoomKind, Status};
use unicode_width::UnicodeWidthStr;

fn start(hold: rimz::ids::HoldKind, since_ms: i64, reason: &str) -> CapacityWaitView {
    CapacityWaitView {
        since: Timestamp::from_millisecond(since_ms).unwrap(),
        gives_up_at: None,
        reason: reason.into(),
        hold: Some(hold),
    }
}

fn task_row(name: &str, kind: TaskKind, status: Status) -> TaskRow {
    let mut row = TaskRow::rowless(name.into(), InProgress::Locked(None), None);
    row.kind = kind;
    row.section = match kind {
        TaskKind::Routine => Section::Routine,
        TaskKind::OneOff => Section::Waiting,
        TaskKind::WakeUp => Section::WakeUps,
    };
    row.state = TaskState::Live;
    row.running_since = None;
    row.fired = false;
    row.status = status;
    row.head = "hourly".into();
    row.trigger = row.head.clone();
    row
}

fn load_entries(
    repo: &Path,
    entries: impl IntoIterator<Item = (&'static str, TaskEntry)>,
) -> TaskCatalog {
    let dir = tempfile::tempdir().unwrap();
    let state = StatePaths::for_project_root_under(repo, &dir.path().join("home")).unwrap();
    let seeded = rimz::config::Tasks(
        entries
            .into_iter()
            .map(|(name, entry)| (name.to_owned(), entry))
            .collect(),
    );
    let instances_path = state.root.join("records/loop-instances.json");
    std::fs::create_dir_all(instances_path.parent().unwrap()).unwrap();
    std::fs::write(&instances_path, serde_json::to_vec(&seeded).unwrap()).unwrap();
    TaskCatalog::load_room_lenient(repo, &state)
}

fn task_row_from_catalog(
    catalog: &TaskCatalog,
    name: &str,
    status: Status,
    now: Timestamp,
) -> TaskRow {
    let task = catalog.visible().get(name).expect("seeded task").clone();
    let zoned = now.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let timing = schedule::TaskTiming::evaluate(
        task.trigger(),
        task.source(),
        task.held(),
        None,
        None,
        &zoned,
    );
    let mut row = task_row(name, task.kind(), status);
    let run_dir = task.entry().run_dir();
    row.worktree = worktree_name(task.entry(), &run_dir);
    row.next_at = timing.next_timestamp();
    row.timing = Some(timing);
    row.task = Some(task);
    row
}

fn run_record(task: &str, result: LoopRunResult, at: Timestamp) -> LoopRunRecord {
    let mut record = LoopRunRecord::new(task, result, run_log::LoopRunMode::Scheduled, 0);
    record.at = at;
    record
}

fn render_room(model: &ListModel, all: bool, width: Option<usize>) -> (String, String) {
    let rooms = model
        .rooms
        .iter()
        .filter(|room| all || room.here)
        .collect::<Vec<_>>();
    let mut out = Vec::new();
    text::write(&mut out, model, &rooms, all, width, None, None).unwrap();
    let raw = String::from_utf8(out).unwrap();
    let plain = anstream::adapter::strip_str(&raw).to_string();
    (raw, plain)
}

#[test]
fn every_status_renders_its_class_glyph_word_and_sorts_by_precedence() {
    use ui::status::{StateRole, role};

    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let theme = rimz::config::ThemeConfig::default();
    let cases = [
        (
            "s-paused",
            Status::Paused { until: now },
            "○",
            "paused",
            StateRole::Neutral,
        ),
        ("s-off", Status::Off, "○", "off", StateRole::Neutral),
        (
            "s-invalid",
            Status::Invalid("bad cron".into()),
            "✗",
            "invalid",
            StateRole::Failed,
        ),
        (
            "s-asking",
            Status::Asking("step 1 asking".into()),
            "!",
            "asking",
            StateRole::Waiting,
        ),
        (
            "s-trust",
            Status::NeedsTrust("task:s-trust new".into()),
            "⊘",
            "needs trust",
            StateRole::Waiting,
        ),
        (
            "s-fix",
            Status::NeedsFix("free disk low".into()),
            "⊘",
            "needs fix",
            StateRole::Waiting,
        ),
        (
            "s-noroom",
            Status::NoRoom(NoRoomKind::Clock),
            "⊘",
            "no room",
            StateRole::Waiting,
        ),
        (
            "s-not-enabled",
            Status::NotEnabled,
            "○",
            "off",
            StateRole::Neutral,
        ),
        (
            "s-disabled",
            Status::Disabled {
                strikes: 3,
                reason: "disabled after 3 strikes".into(),
            },
            "✗",
            "disabled",
            StateRole::Failed,
        ),
        (
            "s-gone",
            Status::CheckoutGone("checkout gone".into()),
            "✗",
            "checkout gone",
            StateRole::Failed,
        ),
        (
            "s-lost",
            Status::Lost("watcher gone".into()),
            "✗",
            "lost",
            StateRole::Failed,
        ),
        (
            "s-pr",
            Status::PrClosed("pr closed".into()),
            "✗",
            "PR closed",
            StateRole::Failed,
        ),
        (
            "s-forge",
            Status::NoForge("no forge".into()),
            "✗",
            "no forge",
            StateRole::Failed,
        ),
        (
            "s-running",
            Status::Running,
            "▸",
            "running",
            StateRole::Working,
        ),
        (
            "s-late",
            Status::Late {
                missed: 4,
                capped: false,
                floor: now,
            },
            "!",
            "late",
            StateRole::Waiting,
        ),
        (
            "s-failing-a",
            Status::Failing("exit 2".into()),
            "✗",
            "failing",
            StateRole::Failed,
        ),
        (
            "s-failing-b",
            Status::Failing("exit 1".into()),
            "✗",
            "failing",
            StateRole::Failed,
        ),
        (
            "s-waiting",
            Status::Waiting,
            "○",
            "waiting",
            StateRole::Neutral,
        ),
        ("s-ok", Status::Ok, "✓", "ok", StateRole::Success),
    ];

    let actual_cells: Vec<_> = cases
        .iter()
        .map(|(name, status, _, _, _)| {
            let cell = status_cell(status, &theme);
            (*name, cell.glyph, cell.word, cell.style)
        })
        .collect();
    let expected_cells: Vec<_> = cases
        .iter()
        .map(|(name, _, glyph, word, state_role)| {
            (*name, (*glyph).to_owned(), *word, role(*state_role))
        })
        .collect();
    assert_eq!(actual_cells, expected_cells);

    let mut custom_theme = rimz::config::ThemeConfig::default();
    custom_theme.glyphs.unicode =
        serde_json::from_value(serde_json::json!({ "workflow": { "held": "H" } })).unwrap();
    for held in [
        Status::NeedsTrust("new".into()),
        Status::NeedsFix("disk".into()),
        Status::NoRoom(NoRoomKind::Forge),
    ] {
        assert_eq!(status_cell(&held, &custom_theme).glyph, "H");
    }

    let tasks = cases
        .iter()
        .rev()
        .map(|(name, status, _, _, _)| task_row(name, TaskKind::Routine, status.clone()))
        .collect();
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
        now,
        warnings: Vec::new(),
        timer_active: false,
        theme,
    };
    let (raw, plain) = render_room(&model, false, None);
    let header = plain
        .lines()
        .find(|line| line.starts_with("STATUS"))
        .unwrap_or_else(|| panic!("missing STATUS header:\n{plain}"));
    assert_eq!(
        header.split_whitespace().collect::<Vec<_>>(),
        ["STATUS", "NAME", "LAST", "NEXT", "TRIGGER"],
        "{plain}"
    );
    for forbidden in [
        "ACTION",
        "WORKTREE",
        "RUNS",
        "NEEDS YOU",
        "→ ",
        "bad cron",
        "free disk low",
    ] {
        assert!(
            !plain.contains(forbidden),
            "unexpected {forbidden:?}:\n{plain}"
        );
    }
    let body_lines: Vec<_> = plain
        .lines()
        .skip_while(|line| !line.starts_with("STATUS"))
        .skip(1)
        .filter(|line| !line.is_empty())
        .collect();
    let actual_rows: Vec<_> = body_lines
        .iter()
        .map(|line| {
            let name = ui::cell_under(&plain, "NAME", line.trim());
            let prefix = line.split(&name).next().unwrap().trim().to_owned();
            (name, prefix)
        })
        .collect();
    let expected_rows: Vec<_> = cases
        .iter()
        .map(|(name, _, glyph, word, _)| ((*name).to_owned(), format!("{glyph} {word}")))
        .collect();
    assert_eq!(actual_rows, expected_rows, "{plain}");
    for (_, _, glyph, word, state_role) in &cases {
        let styled = ui::paint(role(*state_role), &format!("{glyph} {word}"));
        assert!(
            raw.contains(&styled),
            "missing styled {glyph} {word}:\n{raw:?}"
        );
    }
}

#[test]
fn last_next_and_trigger_fold_started_runs_clocks_and_worktree_scope() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let ago = |secs: i64| Timestamp::from_second(now.as_second() - secs).unwrap();
    let in_secs = |secs: i64| Timestamp::from_second(now.as_second() + secs).unwrap();
    let repo = PathBuf::from("/repo");

    let catalog = load_entries(
        &repo,
        [
            (
                "quiet-wins",
                TaskEntry {
                    root: repo.clone(),
                    cron: Some("* * * * *".into()),
                    args: vec!["true".into()],
                    timeout: Some("1m".into()),
                    ..TaskEntry::default()
                },
            ),
            (
                "wt-hourly",
                TaskEntry {
                    root: repo.clone(),
                    cron: Some("17 * * * *".into()),
                    worktree: Some("rimz".into()),
                    args: vec!["true".into()],
                    timeout: Some("1m".into()),
                    ..TaskEntry::default()
                },
            ),
            (
                "wf-only",
                TaskEntry {
                    root: repo.clone(),
                    when: Some(vec!["ci[main]=failed".into()]),
                    repeat: true,
                    args: vec!["true".into()],
                    timeout: Some("1m".into()),
                    ..TaskEntry::default()
                },
            ),
            (
                "fanout",
                TaskEntry {
                    root: repo.clone(),
                    when: Some(vec!["pr=open && team.stage=Done".into()]),
                    repeat: true,
                    each_worktree: true,
                    args: vec!["true".into()],
                    timeout: Some("1m".into()),
                    ..TaskEntry::default()
                },
            ),
            (
                "late-hourly",
                TaskEntry {
                    root: repo.clone(),
                    cron: Some("0 * * * *".into()),
                    args: vec!["true".into()],
                    timeout: Some("1m".into()),
                    ..TaskEntry::default()
                },
            ),
            (
                "paused-cron",
                TaskEntry {
                    root: repo.clone(),
                    cron: Some("*/5 * * * *".into()),
                    args: vec!["true".into()],
                    timeout: Some("1m".into()),
                    ..TaskEntry::default()
                },
            ),
            (
                "noroom-cron",
                TaskEntry {
                    root: repo.clone(),
                    cron: Some("0 7 * * 1-5".into()),
                    args: vec!["true".into()],
                    timeout: Some("1m".into()),
                    ..TaskEntry::default()
                },
            ),
            (
                "running-now",
                TaskEntry {
                    root: repo.clone(),
                    cron: Some("0 * * * *".into()),
                    args: vec!["true".into()],
                    timeout: Some("1m".into()),
                    ..TaskEntry::default()
                },
            ),
        ],
    );

    let mut quiet_wins = task_row_from_catalog(&catalog, "quiet-wins", Status::Ok, now);
    quiet_wins.next_at = Some(in_secs(31));
    quiet_wins.last = Some(LastRun {
        at: ago(2 * 86_400),
        result: LoopRunResult::Failed,
        ok: false,
        streak: 1,
        record: run_record("quiet-wins", LoopRunResult::Failed, ago(2 * 86_400)),
    });
    quiet_wins.quiet = Some(run_log::QuietFires {
        count: 100,
        streak: 100,
        last: run_record("quiet-wins", LoopRunResult::Completed, ago(26)),
    });

    let mut worktree_cron = task_row_from_catalog(&catalog, "wt-hourly", Status::Ok, now);
    worktree_cron.next_at = Some(in_secs(45 * 60));
    worktree_cron.last = Some(LastRun {
        at: ago(14 * 60),
        result: LoopRunResult::Completed,
        ok: true,
        streak: 12,
        record: run_record("wt-hourly", LoopRunResult::Completed, ago(14 * 60)),
    });

    let mut wf_only = task_row_from_catalog(&catalog, "wf-only", Status::Waiting, now);
    wf_only.workflow_started_at = Some(ago(4 * 86_400));

    let mut fanout = task_row_from_catalog(&catalog, "fanout", Status::Ok, now);
    fanout.last = Some(LastRun {
        at: ago(6 * 3_600),
        result: LoopRunResult::Completed,
        ok: true,
        streak: 1,
        record: run_record("fanout", LoopRunResult::Completed, ago(6 * 3_600)),
    });

    let mut late_cron = task_row_from_catalog(
        &catalog,
        "late-hourly",
        Status::Late {
            missed: 4,
            capped: false,
            floor: ago(5 * 3_600),
        },
        now,
    );
    late_cron.next_at = Some(in_secs(36 * 60));

    let mut paused_cron = task_row_from_catalog(
        &catalog,
        "paused-cron",
        Status::Paused {
            until: in_secs(3_600),
        },
        now,
    );
    paused_cron.next_at = Some(in_secs(120));

    let mut noroom_cron = task_row_from_catalog(
        &catalog,
        "noroom-cron",
        Status::NoRoom(NoRoomKind::Clock),
        now,
    );
    noroom_cron.next_at = Some(in_secs(300));

    let mut running_row = task_row_from_catalog(&catalog, "running-now", Status::Running, now);
    running_row.running_since = Some(ago(180));
    running_row.next_at = Some(now);

    let model = ListModel {
        rooms: vec![Room {
            root: repo,
            open: true,
            here: true,
            spend_today_usd: 0.0,
            tasks: vec![
                quiet_wins,
                worktree_cron,
                wf_only,
                fanout,
                late_cron,
                paused_cron,
                noroom_cron,
                running_row,
            ],
            retired: Vec::new(),
        }],
        caller_root: Some("/repo".into()),
        now,
        warnings: Vec::new(),
        timer_active: false,
        theme: rimz::config::ThemeConfig::default(),
    };
    let (_, plain) = render_room(&model, false, None);
    let row_by_name = |name: &str| {
        plain
            .lines()
            .find(|line| line.contains(name))
            .unwrap_or_else(|| panic!("missing row {name}:\n{plain}"))
            .to_owned()
    };
    let expected = [
        ("paused-cron", "—", "—", "every 5m"),
        ("noroom-cron", "—", "—", "cron `0 7 * * 1-5`"),
        ("running-now", "3m ago", "due", "hourly"),
        ("late-hourly", "—", "in 36m", "hourly"),
        ("wf-only", "4d ago", "—", "when ci[main]=failed"),
        (
            "fanout",
            "6h ago",
            "—",
            "each worktree: pr=open && team.stage=Done",
        ),
        ("quiet-wins", "26s ago", "in 31s", "every minute"),
        ("wt-hourly", "14m ago", "in 45m", "hourly at :17 · in rimz"),
    ];
    let actual: Vec<_> = expected
        .iter()
        .map(|(name, _, _, _)| {
            let line = row_by_name(name);
            let cols: Vec<_> = line
                .split("  ")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            (
                *name,
                cols.get(2).copied().unwrap_or("").to_owned(),
                cols.get(3).copied().unwrap_or("").to_owned(),
                cols.get(4).copied().unwrap_or("").to_owned(),
            )
        })
        .collect();
    let expected_owned: Vec<_> = expected
        .iter()
        .map(|(n, l, nx, t)| (*n, (*l).to_owned(), (*nx).to_owned(), (*t).to_owned()))
        .collect();
    assert_eq!(actual, expected_owned, "{plain}");
    assert!(
        !plain.contains("12 in a row"),
        "streak counts must not appear:\n{plain}"
    );
    assert!(!plain.contains("waits for room"), "{plain}");
}

#[test]
fn width_clips_trigger_at_80_and_100_drops_it_at_60_and_leaves_piped_unclipped() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let ago = |secs: i64| Timestamp::from_second(now.as_second() - secs).unwrap();
    let in_secs = |secs: i64| Timestamp::from_second(now.as_second() + secs).unwrap();
    let repo = PathBuf::from("/home/user/workspace/organization/very-long-repository-name-rimz");
    let long_expr =
        "pr=open && team.stage=Done && ci=passed && pr.mergeable=mergeable && pr.review=approved";

    let catalog = load_entries(
        &repo,
        [
            (
                "dependabot-repair",
                TaskEntry {
                    root: repo.clone(),
                    cron: Some("0 * * * *".into()),
                    args: vec!["true".into()],
                    timeout: Some("1m".into()),
                    ..TaskEntry::default()
                },
            ),
            (
                "trunk-install",
                TaskEntry {
                    root: repo.clone(),
                    cron: Some("* * * * *".into()),
                    args: vec!["true".into()],
                    timeout: Some("1m".into()),
                    ..TaskEntry::default()
                },
            ),
            (
                "land",
                TaskEntry {
                    root: repo.clone(),
                    when: Some(vec![long_expr.into()]),
                    repeat: true,
                    each_worktree: true,
                    args: vec!["true".into()],
                    timeout: Some("1m".into()),
                    ..TaskEntry::default()
                },
            ),
        ],
    );

    let mut late = task_row_from_catalog(
        &catalog,
        "dependabot-repair",
        Status::Late {
            missed: 47,
            capped: false,
            floor: ago(2 * 86_400),
        },
        now,
    );
    late.last = Some(LastRun {
        at: ago(2 * 86_400),
        result: LoopRunResult::Completed,
        ok: true,
        streak: 1,
        record: run_record(
            "dependabot-repair",
            LoopRunResult::Completed,
            ago(2 * 86_400),
        ),
    });
    late.next_at = Some(in_secs(36 * 60));

    let mut trunk = task_row_from_catalog(&catalog, "trunk-install", Status::Ok, now);
    trunk.quiet = Some(run_log::QuietFires {
        count: 10,
        streak: 10,
        last: run_record("trunk-install", LoopRunResult::Completed, ago(26)),
    });
    trunk.next_at = Some(in_secs(31));

    let mut land = task_row_from_catalog(&catalog, "land", Status::Ok, now);
    land.last = Some(LastRun {
        at: ago(6 * 3_600),
        result: LoopRunResult::Completed,
        ok: true,
        streak: 1,
        record: run_record("land", LoopRunResult::Completed, ago(6 * 3_600)),
    });

    let wake = task_row("sub-a", TaskKind::WakeUp, Status::Waiting);
    let retired = (0..9)
        .map(|i| Retired {
            name: format!("once-{i}"),
            at: ago((i + 1) * 12 * 3_600),
            result: LoopRunResult::Completed,
            checkout: None,
        })
        .collect();

    let remote_tasks = ["codex-ping", "sonnet-ping"]
        .into_iter()
        .map(|name| {
            task_row(
                name,
                TaskKind::Routine,
                Status::Disabled {
                    strikes: 3,
                    reason: "disabled after 3 strikes".into(),
                },
            )
        })
        .collect();

    let mut model = ListModel {
        rooms: vec![
            Room {
                root: repo.clone(),
                open: true,
                here: true,
                spend_today_usd: 1.50,
                tasks: vec![late, trunk, land, wake],
                retired,
            },
            Room {
                root: "/home/user".into(),
                open: true,
                here: false,
                spend_today_usd: 0.0,
                tasks: remote_tasks,
                retired: Vec::new(),
            },
        ],
        caller_root: Some(repo),
        now,
        warnings: Vec::new(),
        timer_active: false,
        theme: rimz::config::ThemeConfig::default(),
    };
    let original_json = serde_json::to_value(&model.rooms).unwrap();

    for width in [60usize, 80, 100] {
        let (_, plain) = render_room(&model, false, Some(width));
        assert!(
            plain.lines().all(|line| line.width() <= width),
            "line exceeded {width} cols:\n{plain}"
        );
        assert!(
            !plain.lines().next().unwrap().contains("next:"),
            "heading must not repeat next:\n{plain}"
        );
        assert_eq!(
            plain.contains("TRIGGER"),
            width >= 80,
            "width={width}:\n{plain}"
        );
        let trunk_line = plain
            .lines()
            .find(|line| line.contains("trunk-install"))
            .unwrap_or_else(|| panic!("missing trunk-install at {width}:\n{plain}"));
        let cols: Vec<_> = trunk_line
            .split("  ")
            .map(str::trim)
            .filter(|col| !col.is_empty())
            .collect();
        assert_eq!(cols.get(1).copied(), Some("trunk-install"), "{trunk_line}");
        assert_eq!(cols.get(2).copied(), Some("26s ago"), "{trunk_line}");
        assert_eq!(cols.get(3).copied(), Some("in 31s"), "{trunk_line}");
        if width >= 80 {
            let land_line = plain.lines().find(|line| line.contains("land")).unwrap();
            assert!(
                land_line.contains('…'),
                "expected clipped trigger at {width}:\n{plain}"
            );
        }
    }

    let (_, piped) = render_room(&model, false, None);
    let full_trigger = format!("each worktree: {long_expr}");
    assert!(
        piped.contains(&full_trigger),
        "piped must stay unclipped:\n{piped}"
    );
    assert!(!piped.contains('…'), "piped must not clip:\n{piped}");
    assert_eq!(serde_json::to_value(&model.rooms).unwrap(), original_json);

    model.rooms[0].open = false;
    for (timer_active, expected_state) in [(false, "loop timer off"), (true, "loop timer on")] {
        model.timer_active = timer_active;
        for width in [60usize, 80, 100] {
            let (_, plain) = render_room(&model, false, Some(width));
            assert!(
                plain.lines().all(|line| line.width() <= width),
                "closed room (timer={timer_active}) exceeded {width}:\n{plain}"
            );
            assert!(plain.contains("room closed"), "{plain}");
            assert!(plain.contains(expected_state), "{plain}");
            assert_eq!(
                plain.contains("rimz loop timer install"),
                !timer_active,
                "{plain}"
            );
        }
    }
}

#[test]
fn one_offs_wake_ups_and_elsewhere_follow_collapse_and_expand_rules() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let ago = |secs: i64| Timestamp::from_second(now.as_second() - secs).unwrap();
    let in_secs = |secs: i64| Timestamp::from_second(now.as_second() + secs).unwrap();
    let repo = PathBuf::from("/repo");

    let mut unfired_once = task_row("deploy-later", TaskKind::OneOff, Status::Waiting);
    unfired_once.next_at = Some(in_secs(600));
    unfired_once.head = "once at 2026-12-16 12:00".into();

    let mut fired_once = task_row("fired-running", TaskKind::OneOff, Status::Running);
    fired_once.fired = true;
    fired_once.running_since = Some(ago(120));

    let healthy_wake = task_row("sub-ok", TaskKind::WakeUp, Status::Waiting);
    let noroom_wake = task_row(
        "sub-noroom",
        TaskKind::WakeUp,
        Status::NoRoom(NoRoomKind::Forge),
    );
    let unhealthy_wake = task_row(
        "watch-lost",
        TaskKind::WakeUp,
        Status::Lost("watcher gone".into()),
    );

    let retired = vec![
        Retired {
            name: "old-a".into(),
            at: ago(5 * 86_400),
            result: LoopRunResult::Completed,
            checkout: None,
        },
        Retired {
            name: "old-b".into(),
            at: ago(3_600),
            result: LoopRunResult::Failed,
            checkout: None,
        },
    ];

    let remote = Room {
        root: "/other".into(),
        open: false,
        here: false,
        spend_today_usd: 0.0,
        tasks: vec![
            task_row("remote-ok", TaskKind::Routine, Status::Ok),
            task_row(
                "remote-closed",
                TaskKind::Routine,
                Status::NoRoom(NoRoomKind::Clock),
            ),
            task_row(
                "codex-ping",
                TaskKind::Routine,
                Status::Disabled {
                    strikes: 3,
                    reason: "disabled after 3 strikes".into(),
                },
            ),
            task_row(
                "sonnet-ping",
                TaskKind::Routine,
                Status::Disabled {
                    strikes: 3,
                    reason: "disabled after 3 strikes".into(),
                },
            ),
        ],
        retired: Vec::new(),
    };

    let model = ListModel {
        rooms: vec![
            Room {
                root: repo.clone(),
                open: true,
                here: true,
                spend_today_usd: 0.0,
                tasks: vec![
                    unfired_once,
                    fired_once,
                    healthy_wake,
                    noroom_wake,
                    unhealthy_wake,
                ],
                retired,
            },
            remote,
        ],
        caller_root: Some(repo),
        now,
        warnings: Vec::new(),
        timer_active: false,
        theme: rimz::config::ThemeConfig::default(),
    };

    let (_, folded) = render_room(&model, false, Some(80));
    let watch_pos = folded
        .find("watch-lost")
        .unwrap_or_else(|| panic!("{folded}"));
    let wake_pos = folded
        .find("WAKE-UPS")
        .unwrap_or_else(|| panic!("{folded}"));
    assert!(
        watch_pos < wake_pos,
        "unhealthy wake-up must sit above WAKE-UPS:\n{folded}"
    );
    assert!(
        folded.contains("deploy-later"),
        "unfired one-off must be a row:\n{folded}"
    );
    assert!(
        !folded.contains("fired-running") && !folded.contains("old-a") && !folded.contains("old-b"),
        "fired one-offs must collapse:\n{folded}"
    );
    assert!(
        folded.contains("ONE-OFFS  3 fired in the last 5d · rimz loop list --all"),
        "{folded}"
    );
    assert!(
        !folded.contains("sub-ok") && !folded.contains("sub-noroom"),
        "healthy and NoRoom wake-ups must stay folded:\n{folded}"
    );
    assert!(
        folded.contains("WAKE-UPS  3 subscriptions · 1 need you"),
        "{folded}"
    );
    assert!(
        folded.contains("✗ elsewhere: codex-ping, sonnet-ping disabled · rimz loop list --all"),
        "{folded}"
    );
    assert!(
        !folded.contains("remote-ok") && !folded.contains("remote-closed"),
        "healthy and NoRoom remote tasks must not appear in elsewhere:\n{folded}"
    );

    let (_, narrow) = render_room(&model, false, Some(60));
    assert!(
        narrow.lines().all(|line| line.width() <= 60),
        "narrow exceeded 60:\n{narrow}"
    );
    assert!(
        narrow.contains("✗ elsewhere: codex-ping, sonnet-ping disabled\n  → rimz loop list --all"),
        "{narrow}"
    );

    let (_, expanded) = render_room(&model, true, Some(100));
    assert!(
        expanded.contains("fired-running")
            && expanded.contains("old-a")
            && expanded.contains("old-b"),
        "all must expand fired one-offs:\n{expanded}"
    );
    assert!(!expanded.contains("elsewhere:"), "{expanded}");
    assert!(!expanded.contains("rimz loop list --all"), "{expanded}");
}

#[test]
fn capacity_wait_and_closed_room_fanout_keep_json_section_and_trigger() {
    use rimz::harness::schedule::task_record::TaskRecords;
    use rimz::ids::{FireId, HoldKind, TaskId, WorkflowRunId, WorkspaceId};
    use rimz::store::workflow_run::{
        Bounds, Hold, LogCursor, OpenStep, Origin, Record, Starter, Work,
    };

    let now = Timestamp::from_second(100_000).unwrap();
    let zoned = now.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let state = StatePaths::for_project_root_under(&repo, &dir.path().join("home")).unwrap();
    let seeded = rimz::config::Tasks(BTreeMap::from([
        (
            "triage".into(),
            TaskEntry {
                root: repo.clone(),
                cron: Some("0 * * * *".into()),
                args: vec!["true".into()],
                timeout: Some("1m".into()),
                ..TaskEntry::default()
            },
        ),
        (
            "sweep".into(),
            TaskEntry {
                root: repo.clone(),
                when: Some(vec!["pr=merged".into()]),
                hold: Some("3m".into()),
                repeat: true,
                each_worktree: true,
                args: vec!["true".into()],
                timeout: Some("1m".into()),
                ..TaskEntry::default()
            },
        ),
    ]));
    let instances_path = state.root.join("records/loop-instances.json");
    std::fs::create_dir_all(instances_path.parent().unwrap()).unwrap();
    std::fs::write(&instances_path, serde_json::to_vec(&seeded).unwrap()).unwrap();
    let catalog = TaskCatalog::load_room_lenient(&repo, &state);

    let triage_task = catalog.visible().get("triage").expect("triage task");
    let triage_id = TaskId::new();
    let workspace_id = WorkspaceId::from_project_root(&repo);
    let records: TaskRecords = serde_json::from_value(serde_json::json!({
        "version": 1,
        "tasks": {
            triage_id.as_str(): {
                "binding": {
                    "scope": { "workspace": workspace_id },
                    "name": "triage"
                }
            }
        }
    }))
    .unwrap();

    let run_id = WorkflowRunId::new();
    let since = Timestamp::from_millisecond(99_760_000).unwrap();
    let run = Record {
        version: rimz::store::workflow_run::VERSION,
        id: run_id.clone(),
        origin: Origin::Name("sample".into()),
        checkout: repo.clone(),
        args: None,
        engine: 1,
        bounds: Bounds {
            launches: 50,
            steps: 10_000,
            parallel: 8,
            timeout: None,
            expires: None,
            paused: None,
        },
        give_up: None,
        skip_capacity: false,
        launches: 0,
        files: 1,
        log: LogCursor {
            generation: 1,
            length: 0,
            lines: 0,
        },
        display_log: 0,
        journal: 0,
        covered: None,
        open: BTreeMap::from([(
            1,
            OpenStep {
                number: 1,
                parent: None,
                block: "agent".into(),
                object: serde_json::Value::Null,
                digest: String::new(),
                phase: None,
                summary: "wait".into(),
                opened: since,
                attempt: 1,
                expires: None,
                paused: None,
                work: Work::Held {
                    since,
                    hold: Hold::Room {
                        reason: "queued: 1 start ahead".into(),
                        kind: Some(HoldKind::Queue),
                        key: None,
                    },
                },
                last_look: None,
            },
        )]),
        owed: Vec::new(),
        ended: None,
        created_at: since,
        starter: Starter::Task {
            task: "triage".into(),
            fire: FireId::new(&triage_id),
            evidence: None,
            facts: serde_json::Value::Null,
            manual: false,
            booked_by: Vec::new(),
            on: None,
            booked_tier: None,
        },
        booked_tier: None,
        parent_run: None,
        depth: 0,
        report: false,
    };
    let run_paths = state.workflow_run(&run_id);
    std::fs::create_dir_all(&run_paths.home).unwrap();
    std::fs::write(&run_paths.record, serde_json::to_vec(&run).unwrap()).unwrap();

    let open_reader = attention::RoomReader::new(&repo, Some(&state), None, &records, true, &zoned);
    let triage_reading = open_reader.evaluate(
        "triage",
        triage_task,
        attention::TaskInput {
            stats: None,
            lock: None,
        },
    );
    let triage_row = TaskRow::from_reading(
        "triage",
        triage_task,
        triage_reading,
        RowContext {
            reader: &open_reader,
            clocks_kept: true,
            stats: None,
            zone: zoned.time_zone(),
            now,
        },
    );
    let triage_json = serde_json::to_value(&triage_row).unwrap();
    assert_eq!(triage_json["section"], "routine", "{triage_json}");
    assert_eq!(
        triage_json["capacity_wait"]["hold"], "queue",
        "{triage_json}"
    );
    assert!(triage_json.get("attention").is_none(), "{triage_json}");

    let sweep_task = catalog.visible().get("sweep").expect("sweep task");
    let closed_reader =
        attention::RoomReader::new(&repo, Some(&state), None, &records, false, &zoned);
    let sweep_reading = closed_reader.evaluate(
        "sweep",
        sweep_task,
        attention::TaskInput {
            stats: None,
            lock: None,
        },
    );
    let sweep_row = TaskRow::from_reading(
        "sweep",
        sweep_task,
        sweep_reading,
        RowContext {
            reader: &closed_reader,
            clocks_kept: false,
            stats: None,
            zone: zoned.time_zone(),
            now,
        },
    );
    let sweep_json = serde_json::to_value(&sweep_row).unwrap();
    assert_eq!(
        sweep_json["trigger"], "when pr=merged · for 3m · each worktree",
        "{sweep_json}"
    );
    assert!(
        !sweep_json.to_string().contains("room's sidebar"),
        "{sweep_json}"
    );
}

#[test]
fn row_colors_follow_state_not_name_or_trigger_prefixes() {
    use ui::status::{StateRole, role};

    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let mut office = task_row("office-sync", TaskKind::Routine, Status::Ok);
    office.head = "off branch=main".into();
    office.trigger = office.head.clone();
    let mut check_name = task_row("✓sync", TaskKind::Routine, Status::Failing("boom".into()));
    check_name.head = "off branch=main".into();
    check_name.trigger = check_name.head.clone();
    let model = ListModel {
        rooms: vec![Room {
            root: "/repo".into(),
            open: true,
            here: true,
            spend_today_usd: 0.0,
            tasks: vec![office, check_name],
            retired: Vec::new(),
        }],
        caller_root: Some("/repo".into()),
        now,
        warnings: Vec::new(),
        timer_active: false,
        theme: rimz::config::ThemeConfig::default(),
    };

    let (raw, _) = render_room(&model, false, None);
    let ok_line = raw
        .lines()
        .find(|line| line.contains("office-sync"))
        .expect(&raw);
    assert!(
        ok_line.contains(&ui::paint(role(StateRole::Success), "✓ ok"))
            && ok_line.contains("  office-sync  ")
            && ok_line.ends_with("  off branch=main"),
        "name and trigger must not inherit status color:\n{ok_line:?}"
    );
    let fail_line = raw.lines().find(|line| line.contains("✓sync")).expect(&raw);
    assert!(
        fail_line.contains(&ui::paint(role(StateRole::Failed), "✗ failing"))
            && fail_line.contains("  ✓sync  ")
            && fail_line.ends_with("  off branch=main"),
        "leading glyph in name must not repaint name or trigger:\n{fail_line:?}"
    );
}

#[test]
fn rowless_held_lock_renders_in_main_table_while_consumed_one_off_folds() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let lock_row = TaskRow::rowless(
        "orphan".into(),
        InProgress::Locked(Some(RunLockInfo {
            pid: 42,
            started_at: Timestamp::from_second(now.as_second() - 180).unwrap(),
        })),
        None,
    );
    let consumed_row = TaskRow::rowless(
        "consumed".into(),
        InProgress::Run {
            since: Timestamp::from_second(now.as_second() - 240).unwrap(),
            executing: true,
        },
        None,
    );
    let model = ListModel {
        rooms: vec![Room {
            root: "/repo".into(),
            open: true,
            here: true,
            spend_today_usd: 0.0,
            tasks: vec![lock_row, consumed_row],
            retired: Vec::new(),
        }],
        caller_root: Some("/repo".into()),
        now,
        warnings: Vec::new(),
        timer_active: false,
        theme: rimz::config::ThemeConfig::default(),
    };

    let (_, default_out) = render_room(&model, false, None);
    assert!(
        default_out.lines().any(|line| {
            line.starts_with("▸ running")
                && line.contains("orphan")
                && line.contains("3m ago")
                && line.contains("one-shot fired")
        }),
        "rowless held lock must stay in main table:\n{default_out}"
    );
    assert!(
        !default_out.contains("consumed")
            && default_out.contains("ONE-OFFS  1 fired 4m ago · rimz loop list --all"),
        "consumed one-off still folds into ONE-OFFS:\n{default_out}"
    );

    let (_, all_out) = render_room(&model, true, None);
    assert!(
        all_out.lines().any(|line| {
            line.trim_start().starts_with("▸ running")
                && line.contains("consumed")
                && line.contains("4m ago")
        }),
        "{all_out}"
    );

    let mut verbatim = task_row("raw-head", TaskKind::Routine, Status::Ok);
    verbatim.head = "cron `0 * * * *`".into();
    verbatim.trigger = verbatim.head.clone();
    let verbatim_model = ListModel {
        rooms: vec![Room {
            root: "/repo".into(),
            open: true,
            here: true,
            spend_today_usd: 0.0,
            tasks: vec![verbatim],
            retired: Vec::new(),
        }],
        caller_root: Some("/repo".into()),
        now,
        warnings: Vec::new(),
        timer_active: false,
        theme: rimz::config::ThemeConfig::default(),
    };
    let (_, verbatim_out) = render_room(&verbatim_model, false, None);
    assert!(
        verbatim_out.contains("cron `0 * * * *`"),
        "row with no task must print stored head verbatim:\n{verbatim_out}"
    );
}

#[test]
fn capacity_json_retains_the_typed_hold_and_omits_unknown() {
    let mut view = start(rimz::ids::HoldKind::Disk, 0, "free disk low");
    assert_eq!(serde_json::to_value(&view).unwrap()["hold"], "disk");
    view.hold = None;
    assert!(serde_json::to_value(&view).unwrap().get("hold").is_none());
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
        created_at: Timestamp::from_second(100).unwrap(),
        live: true,
        has_record: true,
        command: None,
        child: false,
        duration_ms: None,
    };
    assert_eq!(
        serde_json::to_value(&row).unwrap()["detail"],
        "1 open step(s) · started 1m ago"
    );
    row.detail.clear();
    assert!(serde_json::to_value(&row).unwrap().get("detail").is_none());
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
    let make_wake = |name: &str, head: &str, status: Status| {
        let task = catalog.visible().get(name).expect("seeded wake").clone();
        let mut row = task_row(name, TaskKind::WakeUp, status);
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
                make_wake(
                    "ci-wait",
                    "when ci=passed",
                    Status::NoRoom(NoRoomKind::Forge),
                ),
                make_wake(
                    "stage-wait",
                    "when team.stage=Done",
                    Status::NoRoom(NoRoomKind::Clock),
                ),
                make_wake("pr-sub", "when pr=open", Status::NoRoom(NoRoomKind::Forge)),
                make_wake("sig-sub", "ci.failed", Status::Waiting),
            ],
            retired: Vec::new(),
        }],
        caller_root: Some(repo.clone()),
        now,
        warnings: Vec::new(),
        timer_active: false,
        theme: rimz::config::ThemeConfig::default(),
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

    model.rooms[0].tasks[0].open_status = Some(Status::Failing("exit 1".into()));
    let mut troubled = Vec::new();
    text::write(
        &mut troubled,
        &model,
        &[&model.rooms[0]],
        false,
        None,
        Some(&repo),
        None,
    )
    .unwrap();
    let troubled =
        anstream::adapter::strip_str(std::str::from_utf8(&troubled).unwrap()).to_string();
    assert!(
        troubled
            .lines()
            .any(|line| line.starts_with("⊘ no room") && line.contains("ci-wait")),
        "{troubled}"
    );
    assert!(
        troubled
            .contains("WAKE-UPS  2 waits · 2 subscriptions · 1 need you · rimz loop list --all"),
        "{troubled}"
    );
    model.rooms[0].tasks[0].open_status = None;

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
    let expanded_lines: Vec<_> = expanded.lines().collect();
    let line_after = |needle: &str| {
        let index = expanded_lines
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("missing `{needle}`:\n{expanded}"));
        expanded_lines.get(index + 1).copied().unwrap_or("")
    };
    assert!(
        line_after("ci-wait").contains(hint),
        "ci-wait must carry forge notice:\n{expanded}"
    );
    assert!(
        !line_after("stage-wait").contains(hint),
        "stage-wait must not carry forge notice:\n{expanded}"
    );
    assert!(
        line_after("team recon#lane").contains(hint),
        "pr-sub under team recon#lane must carry forge notice:\n{expanded}"
    );
    assert!(
        !line_after("team other#lane").contains(hint),
        "sig-sub under team other#lane must not carry forge notice:\n{expanded}"
    );

    let source = crate::cli::wake_view::room_source(&repo);
    let wake_rows: Vec<_> = model.rooms[0]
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
                &source,
                now,
            )
        })
        .collect();
    let mut direct = Vec::new();
    crate::cli::wake_view::write_room(&mut direct, &wake_rows, None, None, &repo, now, |_| None)
        .unwrap();
    let direct = anstream::adapter::strip_str(std::str::from_utf8(&direct).unwrap()).to_string();
    assert!(
        !direct.contains(hint),
        "direct write_room without notice callback must omit forge notice:\n{direct}"
    );

    let json = serde_json::to_value(&model.rooms[0]).unwrap();
    assert!(!json.to_string().contains("room's sidebar"), "{json}");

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
fn held_view_for_unreadable_item_omits_grant_command_and_list_shows_status_word_only() {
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
    assert!(view_json.get("grant_command").is_none(), "{view_json}");
    assert_eq!(
        view_json["remedy"],
        "fix readability, then run `rimz trust grant workflow:ship`"
    );

    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let mut row = task_row(
        "audit",
        TaskKind::Routine,
        Status::NeedsTrust("blocked · reaches workflow:ship unreadable".into()),
    );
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
        theme: rimz::config::ThemeConfig::default(),
    };
    let (_, plain) = render_room(&model, false, None);
    assert!(plain.contains("⊘ needs trust"), "{plain}");
    assert!(!plain.contains("→ "), "{plain}");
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

#[test]
fn fired_one_off_with_problem_status_stays_in_table_and_leaves_one_offs() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let ago = |secs: i64| Timestamp::from_second(now.as_second() - secs).unwrap();
    let repo = PathBuf::from("/repo");

    let mut asking_once = task_row(
        "once-asking",
        TaskKind::OneOff,
        Status::Asking("1 run(s) waiting on you".into()),
    );
    asking_once.fired = true;
    asking_once.attention = Some(Attention::Parked);
    asking_once.workflow_started_at = Some(ago(120));

    let mut held_once = task_row(
        "once-held",
        TaskKind::OneOff,
        Status::NeedsFix("free disk low".into()),
    );
    held_once.fired = true;
    held_once.attention = Some(Attention::Held);
    held_once.workflow_started_at = Some(ago(180));

    let mut ok_once = task_row("once-done", TaskKind::OneOff, Status::Ok);
    ok_once.fired = true;
    ok_once.workflow_started_at = Some(ago(600));

    let model = ListModel {
        rooms: vec![Room {
            root: repo.clone(),
            open: true,
            here: true,
            spend_today_usd: 0.0,
            tasks: vec![asking_once, held_once, ok_once],
            retired: Vec::new(),
        }],
        caller_root: Some(repo),
        now,
        warnings: Vec::new(),
        timer_active: false,
        theme: rimz::config::ThemeConfig::default(),
    };

    let (_, folded) = render_room(&model, false, Some(100));
    let asking_pos = folded
        .find("once-asking")
        .unwrap_or_else(|| panic!("{folded}"));
    let held_pos = folded
        .find("once-held")
        .unwrap_or_else(|| panic!("{folded}"));
    let one_offs_pos = folded
        .find("ONE-OFFS")
        .unwrap_or_else(|| panic!("{folded}"));
    assert!(
        asking_pos < one_offs_pos && held_pos < one_offs_pos,
        "{folded}"
    );
    assert!(
        folded
            .lines()
            .any(|line| line.starts_with("! asking") && line.contains("once-asking"))
            && folded
                .lines()
                .any(|line| line.starts_with("⊘ needs fix") && line.contains("once-held")),
        "{folded}"
    );
    assert!(
        folded.contains("ONE-OFFS  1 fired 10m ago · rimz loop list --all"),
        "{folded}"
    );
    assert!(!folded.contains("once-done"), "{folded}");

    let (_, expanded) = render_room(&model, true, Some(100));
    assert_eq!(expanded.matches("once-asking").count(), 1, "{expanded}");
    assert_eq!(expanded.matches("once-held").count(), 1, "{expanded}");
    assert!(
        expanded.contains("ONE-OFFS  1 fired 10m ago\n"),
        "{expanded}"
    );
    assert!(expanded.contains("once-done"), "{expanded}");
}

#[test]
fn elsewhere_groups_closed_room_troubled_tasks_under_open_status_word() {
    let now = Timestamp::from_second(1_700_000_000).unwrap();
    let repo = PathBuf::from("/repo");
    let mut disabled = task_row(
        "codex-ping",
        TaskKind::Routine,
        Status::NoRoom(NoRoomKind::Clock),
    );
    disabled.attention = Some(Attention::Strikes);
    disabled.open_status = Some(Status::Disabled {
        strikes: 3,
        reason: "disabled after 3 strikes".into(),
    });
    let mut failing = task_row(
        "lint-job",
        TaskKind::Routine,
        Status::NoRoom(NoRoomKind::Clock),
    );
    failing.attention = Some(Attention::Failing);
    failing.open_status = Some(Status::Failing("exit 1".into()));
    let healthy_closed = task_row(
        "quiet-job",
        TaskKind::Routine,
        Status::NoRoom(NoRoomKind::Clock),
    );

    let model = ListModel {
        rooms: vec![
            Room {
                root: repo.clone(),
                open: true,
                here: true,
                spend_today_usd: 0.0,
                tasks: vec![task_row("local", TaskKind::Routine, Status::Ok)],
                retired: Vec::new(),
            },
            Room {
                root: PathBuf::from("/other"),
                open: false,
                here: false,
                spend_today_usd: 0.0,
                tasks: vec![disabled, failing, healthy_closed],
                retired: Vec::new(),
            },
        ],
        caller_root: Some(repo),
        now,
        warnings: Vec::new(),
        timer_active: false,
        theme: rimz::config::ThemeConfig::default(),
    };

    let (_, out) = render_room(&model, false, Some(100));
    assert!(
        out.contains("✗ elsewhere: codex-ping disabled · lint-job failing · rimz loop list --all"),
        "{out}"
    );
    assert!(!out.contains("quiet-job"), "{out}");
    assert!(!out.contains("no room"), "{out}");
}

#[test]
fn capacity_wait_of_step_inherits_run_give_up_and_renders_deadline() {
    use rimz::ids::{FireId, HoldKind, TaskId, WorkflowRunId};
    use rimz::store::workflow_run::{
        Bounds, Hold, LogCursor, OpenStep, Origin, Record, Starter, Work,
    };

    let since = Timestamp::from_second(1_700_000_000).unwrap();
    let now = Timestamp::from_second(1_700_000_040).unwrap();
    let deadline = Timestamp::from_second(1_700_000_640).unwrap();
    let run = Record {
        version: rimz::store::workflow_run::VERSION,
        id: WorkflowRunId::new(),
        origin: Origin::Name("sample".into()),
        checkout: PathBuf::from("/repo"),
        args: None,
        engine: 1,
        bounds: Bounds {
            launches: 50,
            steps: 10_000,
            parallel: 8,
            timeout: None,
            expires: None,
            paused: None,
        },
        give_up: Some(deadline),
        skip_capacity: false,
        launches: 0,
        files: 1,
        log: LogCursor {
            generation: 1,
            length: 0,
            lines: 0,
        },
        display_log: 0,
        journal: 0,
        covered: None,
        open: BTreeMap::from([(
            1,
            OpenStep {
                number: 1,
                parent: None,
                block: "agent".into(),
                object: serde_json::Value::Null,
                digest: String::new(),
                phase: None,
                summary: "wait".into(),
                opened: since,
                attempt: 1,
                expires: None,
                paused: None,
                work: Work::Held {
                    since,
                    hold: Hold::Room {
                        reason: "5h headroom short".into(),
                        kind: Some(HoldKind::Capacity),
                        key: None,
                    },
                },
                last_look: None,
            },
        )]),
        owed: Vec::new(),
        ended: None,
        created_at: since,
        starter: Starter::Task {
            task: "triage".into(),
            fire: FireId::new(&TaskId::new()),
            evidence: None,
            facts: serde_json::Value::Null,
            manual: false,
            booked_by: Vec::new(),
            on: None,
            booked_tier: None,
        },
        booked_tier: None,
        parent_run: None,
        depth: 0,
        report: false,
    };

    let view = CapacityWaitView::of_step(&run, &run.open[&1]).expect("held step produces view");
    assert_eq!(view.gives_up_at, Some(deadline));
    assert!(
        view.text(now).contains("gives up"),
        "expected gives-up deadline in held text: {}",
        view.text(now)
    );
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(json["gives_up_at"], serde_json::json!(deadline));
}
