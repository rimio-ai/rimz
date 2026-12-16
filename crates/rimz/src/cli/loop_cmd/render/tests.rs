use super::*;

fn collapsed_run_rows(records: &[LoopRunRecord]) -> Vec<CollapsedRunRow<'_>> {
    super::collapsed_run_rows(records, &refused_fire_attribution(records), true)
}

fn write_runs_table(
    out: &mut impl Write,
    records: &[LoopRunRecord],
    limit: usize,
    now: Timestamp,
) -> std::io::Result<()> {
    let mut view = show_view(false);
    view.records = records.to_vec();
    view.now_zoned = now.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    view.quiet = None;
    view.workflow_runs.clear();
    write_history(out, &view, limit, now)
}

fn show_view(each_worktree: bool) -> ShowView {
    let now = Timestamp::from_second(100).unwrap();
    let entry = TaskEntry {
        root: "/repo".into(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec!["pr=open && ci=passed".into()]),
        once_per_checkout: Some(each_worktree),
        each_worktree,
        ..TaskEntry::default()
    };
    let timing = schedule::TaskTiming::evaluate(
        schedule::TaskShape::compile("sweep", &entry).trigger(),
        TaskSource::Config,
        None,
        None,
        None,
        &now.to_zoned_datetime(jiff::tz::TimeZone::UTC),
    );
    let mut failed = record(20, LoopRunResult::Errored);
    failed.error = Some("launch failed".into());
    ShowView {
        capacity: BTreeMap::new(),
        name: "sweep".into(),
        kind: schedule::TaskKind::Routine,
        entry,
        source: TaskSource::Config,
        held: None,
        timing,
        status: attention::Status::Ok,
        theme: rimz::config::ThemeConfig::default(),
        timer_active: false,
        other_root: None,
        width: None,
        blocker_states: BTreeMap::new(),
        now_zoned: now.to_zoned_datetime(jiff::tz::TimeZone::UTC),
        records: vec![failed],
        quiet: None,
        launch: None,
        heard: None,
        in_progress: None,
        backlog: None,
        condition: "    pr=open     ✓ open\n    ci=passed   ? not checked yet\n".into(),
        subscriptions: vec![SubscriptionView {
            name: "wake".into(),
            checkout: "/repo/newer".into(),
            target: None,
            signal: Some("ci.failed".into()),
            last: "never fired".into(),
            last_style: ui::palette::muted(),
        }],
        room_is_open: false,
        strike_count: 0,
        you: false,
        booker: None,
        worktrees: [("older", 10), ("newer", 90)]
            .map(|(name, second)| schedule::fanout::CheckoutCondition {
                checkout: PathBuf::from(format!("/repo/{name}")),
                name: name.into(),
                state: schedule::fanout::CheckoutState::Launched {
                    at: Timestamp::from_second(second).unwrap(),
                },
            })
            .into(),
        worktrees_error: None,
        workflow_runs: Vec::new(),
        launches: Vec::new(),
        all: false,
    }
}

fn show_text(view: &ShowView) -> String {
    let mut out = Vec::new();
    render_show(&mut out, view, 10).unwrap();
    anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string()
}

fn workflow_view() -> ShowView {
    let mut view = show_view(true);
    view.entry.once_per_checkout = None;
    view.records.clear();
    view.subscriptions.clear();
    view.worktrees.clear();
    let runs = ["running", "failed", "done", "canceled", "gone"]
        .into_iter()
        .enumerate()
        .map(|(index, state)| (state, state, 10 + index as i64))
        .collect::<Vec<_>>();
    with_runs(&mut view, &runs);
    view
}

/// A workflow run fire `fire` of `sweep` started in `checkout` at `second`: `running` with its
/// step 1 (`step`) open since 30 s later, else ended then `done`, `canceled`, or `failed` with
/// the reason `<step> failed`.
fn run_record(
    id: &rimz::ids::WorkflowRunId,
    fire: &rimz::ids::FireId,
    checkout: &Path,
    state: &str,
    step: &str,
    second: i64,
) -> rimz::store::workflow_run::Record {
    let at = Timestamp::from_second(second).unwrap();
    let later = at + jiff::SignedDuration::from_secs(30);
    let (open, ended) = match state {
        "running" => (
            serde_json::json!({"1": {
                "number": 1, "block": "agent", "object": null, "digest": "", "summary": step,
                "opened": later, "attempt": 1, "work": {"kind": "watch"},
            }}),
            serde_json::Value::Null,
        ),
        "done" => (
            serde_json::json!({}),
            serde_json::json!({"ending": {"state": "done", "result": null}, "at": later}),
        ),
        "failed" => (
            serde_json::json!({}),
            serde_json::json!({
                "ending": {"state": "failed", "reason": format!("{step} failed")}, "at": later,
            }),
        ),
        _ => (
            serde_json::json!({}),
            serde_json::json!({"ending": {"state": state}, "at": later}),
        ),
    };
    serde_json::from_value(serde_json::json!({
        "version": rimz::store::workflow_run::VERSION, "id": id, "origin": {"name": "review"},
        "checkout": checkout, "engine": 1,
        "bounds": {"launches": 50, "steps": 10_000, "parallel": 8},
        "launches": 0, "files": 1, "log": {"generation": 1, "length": 0, "lines": 0},
        "journal": 0, "open": open, "ended": ended, "created_at": at,
        "starter": {"by": "task", "task": "sweep", "fire": fire},
    }))
    .unwrap()
}

/// Each `(checkout, state, second)` as a fire of the task into `/repo/<checkout>` whose
/// workflow run is in `state` (`gone`: its record is no longer on disk) from 30 s after its
/// fire; a `Workflow` worktree row each, and the run rows `loop show` projects from the task
/// record's marks.
/// The id of the run `with_runs` launched in worktree `name`.
fn run_of(view: &ShowView, name: &str) -> String {
    view.worktrees
        .iter()
        .find_map(|row| match &row.state {
            CheckoutState::Workflow { run, .. } if row.name == name => Some(run.to_string()),
            _ => None,
        })
        .unwrap()
}

/// The id tail the worktrees table names that run by.
fn tail_of(view: &ShowView, name: &str) -> String {
    let id = run_of(view, name);
    id[id.len() - 12..].to_owned()
}

fn with_runs(view: &mut ShowView, runs: &[(&str, &str, i64)]) {
    use rimz::harness::schedule::task_record::FireMark;
    let task = sweep_id();
    let mut record = sweep_record();
    let mut records = Vec::new();
    for &(name, state, second) in runs {
        let id = rimz::ids::WorkflowRunId::new();
        let at = Timestamp::from_second(second).unwrap();
        let checkout = PathBuf::from(format!("/repo/{name}"));
        let fire = rimz::ids::FireId::new(task);
        if state != "gone" {
            records.push(run_record(&id, &fire, &checkout, state, "gate", second));
        }
        record.marks.insert(
            checkout.clone(),
            FireMark {
                fire,
                at,
                booked_by: Vec::new(),
                on: None,
                report: None,
                once: false,
                run: Some(id.clone()),
                scope: rimz::harness::schedule::task_record::ScopeKind::Worktree,
                result: None,
                kind: None,
                target: None,
                manual: false,
                opener: None,
                child: None,
            },
        );
        view.worktrees.push(CheckoutCondition {
            checkout,
            name: name.into(),
            state: CheckoutState::Workflow { run: id, at },
        });
    }
    view.workflow_runs = list::WorkflowRunRow::for_show(
        &records,
        Some((task, &record)),
        &rimz::store::workflow_run::StepAgents::new(&[], &[]),
        view.now_zoned.timestamp(),
    );
}

#[test]
fn workflow_run_projection_keeps_terminal_and_gone_launches() {
    let view = workflow_view();
    let json = serde_json::to_value(&view.workflow_runs).unwrap();
    assert_eq!(json.as_array().unwrap().len(), 5, "{json}");
    let gone = json
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["state"] == "gone")
        .unwrap();
    let CheckoutState::Workflow { run, at } = &view.worktrees[4].state else {
        panic!("workflow fixture");
    };
    assert_eq!(
        gone,
        &serde_json::json!({
            "id": run, "checkout": "/repo/gone", "state": "gone", "since": at,
        })
    );
    assert_eq!(
        json.as_array()
            .unwrap()
            .iter()
            .filter(|row| row["state"] == "running")
            .count(),
        1
    );
}

#[test]
fn workflow_worktrees_keep_attention_and_unfold_finished_runs() {
    let mut view = workflow_view();
    let text = show_text(&view);
    assert!(text.contains("RUN") && !text.contains("LEADER"), "{text}");
    for (index, shown) in ["running · step 1", "failed · gate failed"]
        .into_iter()
        .enumerate()
    {
        let CheckoutState::Workflow { run, .. } = &view.worktrees[index].state else {
            panic!("workflow fixture");
        };
        assert!(
            text.lines()
                .any(|line| line.contains(&format!("{}  {shown}", run.short()))),
            "{text}"
        );
    }
    assert!(
        text.contains("1 canceled") && text.contains("1 done") && text.contains("1 gone"),
        "{text}"
    );
    assert!(
        text.contains("newest gone")
            && text.contains("→ all worktrees: rimz loop show sweep --all"),
        "{text}"
    );
    view.all = true;
    let all = show_text(&view);
    assert!(!all.contains("3  launched:"), "{all}");
    for (index, state) in ["done", "canceled", "gone"].into_iter().enumerate() {
        let CheckoutState::Workflow { run, .. } = &view.worktrees[index + 2].state else {
            panic!("workflow fixture");
        };
        assert!(
            all.lines()
                .any(|line| line.contains(&format!("{}  {state}", run.short()))),
            "{all}"
        );
    }
}

#[test]
fn workflow_worktrees_json_joins_the_same_run_projection() {
    let view = workflow_view();
    let runs = serde_json::to_value(&view.workflow_runs).unwrap();
    let worktrees = serde_json::to_value(worktrees_json(&view)).unwrap();
    for row in worktrees.as_array().unwrap() {
        let run = runs
            .as_array()
            .unwrap()
            .iter()
            .find(|run| run["checkout"] == row["checkout"])
            .unwrap();
        let checkout = view
            .worktrees
            .iter()
            .find(|checkout| serde_json::json!(checkout.checkout) == row["checkout"])
            .unwrap();
        let CheckoutState::Workflow { at, .. } = &checkout.state else {
            panic!("workflow fixture");
        };
        let entered_at = if run["state"] == "gone" {
            *at
        } else {
            *at + jiff::SignedDuration::from_secs(30)
        };
        assert_eq!(&row["run"], run, "{row}");
        assert_eq!(row["since"], serde_json::json!(at));
        assert_eq!(run["since"], serde_json::json!(entered_at));
        for key in ["leader", "leader_status", "armed"] {
            assert!(row.get(key).is_none(), "{row}");
        }
    }
}

#[test]
fn marks_with_a_result_show_it_as_their_run_state() {
    use rimz::harness::schedule::task_record::FireMark;
    let mut view = workflow_view();
    let task = sweep_id();
    let mut record = sweep_record();
    let results = [
        Some(LoopRunResult::Completed),
        Some(LoopRunResult::Failed),
        Some(LoopRunResult::Canceled),
        Some(LoopRunResult::VerifyFailed),
        None,
    ];
    for (index, result) in results.into_iter().enumerate() {
        let at = Timestamp::from_second(20 + index as i64).unwrap();
        let checkout = PathBuf::from(format!("/repo/mark{index}"));
        let run = rimz::ids::WorkflowRunId::new();
        record.marks.insert(
            checkout.clone(),
            FireMark {
                fire: rimz::ids::FireId::new(task),
                at,
                booked_by: Vec::new(),
                on: None,
                report: None,
                once: false,
                run: Some(run.clone()),
                scope: rimz::harness::schedule::task_record::ScopeKind::Worktree,
                result,
                kind: None,
                target: None,
                manual: false,
                opener: None,
                child: None,
            },
        );
        view.worktrees.push(CheckoutCondition {
            checkout,
            name: format!("mark{index}"),
            state: CheckoutState::Workflow { run, at },
        });
    }
    let agents = rimz::store::workflow_run::StepAgents::new(&[], &[]);
    let mut rows = list::WorkflowRunRow::for_show(
        &[],
        Some((task, &record)),
        &agents,
        view.now_zoned.timestamp(),
    );
    assert_eq!(
        rows.iter().map(|row| row.state).collect::<Vec<_>>(),
        ["done", "failed", "canceled", "verify failed", "gone"]
    );
    let json = serde_json::to_value(&rows).unwrap();
    assert_eq!(json[0]["state"], "done", "{json}");
    let ended = run_record(
        &rimz::ids::WorkflowRunId::new(),
        &rimz::ids::FireId::new(task),
        Path::new("/repo/ended"),
        "done",
        "gate",
        30,
    );
    rows.push(list::WorkflowRunRow::of_record(
        &ended,
        &agents,
        view.now_zoned.timestamp(),
    ));
    #[derive(clap::Parser)]
    struct Flags {
        #[command(flatten)]
        globals: GlobalFlags,
    }
    let globals = <Flags as clap::Parser>::parse_from(["rimz"]).globals;
    name_workflow_runs(&mut rows, Path::new("/repo"), &globals);
    assert!(
        rows[..5].iter().all(|row| row.command.is_none()),
        "recordless mark rows must not carry a workflow show command"
    );
    assert!(
        rows[5]
            .command
            .as_deref()
            .is_some_and(|command| command.contains(&format!("workflow show {}", rows[5].id))),
        "record-backed row must carry its workflow show command"
    );
    rows.pop();
    view.workflow_runs.extend(rows);
    let text = show_text(&view);
    for count in ["2 done", "2 canceled", "2 gone", "1 verify failed"] {
        assert!(text.contains(count), "{text}");
    }
    assert!(!text.contains("completed"), "{text}");
    let CheckoutState::Workflow { run, .. } = &view.worktrees[6].state else {
        panic!("workflow fixture");
    };
    assert!(text.contains(&format!("{}  failed", run.short())), "{text}");
}

#[test]
fn history_includes_workflow_runs_with_short_ids_and_gone_state() {
    let mut view = workflow_view();
    view.entry.each_worktree = false;
    view.worktrees.clear();
    let text = show_text(&view);
    assert!(text.contains("\nHISTORY (newest first)\n"), "{text}");
    assert!(!text.contains("\nRUNS\n"), "{text}");
    for run in &view.workflow_runs {
        assert_eq!(text.matches(&short_run_id(&run.id)).count(), 1, "{text}");
    }
    assert!(text.contains("○ gone"), "{text}");
}

#[test]
fn show_header_names_status_and_worktree_scope_once() {
    let mut view = show_view(false);
    view.entry.dir = Some("/repo/card-ux".into());
    view.status = attention::Status::Waiting;
    let text = show_text(&view);
    assert_eq!(text.lines().next(), Some("sweep · ○ waiting"), "{text}");
    assert!(text.contains(" · in card-ux"), "{text}");
    assert!(text.contains("  dir /repo/card-ux\n"), "{text}");
}

#[test]
fn show_keeps_grouped_condition_and_hold_once_for_each_scope() {
    for each in [false, true] {
        let mut view = show_view(each);
        view.entry.when = Some(vec!["pr=open || (ci=passed && !pr.queue=queued)".into()]);
        view.entry.hold = Some("5m".into());
        view.timing = schedule::TaskTiming::evaluate(
            schedule::TaskShape::compile("sweep", &view.entry).trigger(),
            TaskSource::Config,
            None,
            None,
            None,
            &view.now_zoned,
        );
        let text = show_text(&view);
        let expression = "when pr=open || ci=passed && !pr.queue=queued, for 5m";
        assert_eq!(text.matches(expression).count(), 1, "{text}");
        let following = if each {
            "WORKTREES"
        } else {
            "    pr=open     ✓"
        };
        assert!(
            text.find(expression).unwrap() < text.find(following).unwrap(),
            "{text}"
        );
    }
}

#[test]
fn show_keeps_recent_overlapping_runs() {
    let mut view = show_view(false);
    view.records = vec![
        record(10, LoopRunResult::Overlapped),
        record(20, LoopRunResult::Completed),
    ];
    let text = show_text(&view);
    assert!(text.contains("HISTORY (newest first)"), "{text}");
    assert!(text.contains("skipped"), "{text}");
}

#[test]
fn worktrees_unread_cells_are_unknown_with_a_reason() {
    use schedule::fanout::CheckoutState;
    let mut view = worktree_view();
    view.worktrees.retain(|row| row.name == "ready");
    let CheckoutState::Ready { verdict, .. } = &mut view.worktrees[0].state else {
        panic!("ready fixture")
    };
    verdict.readings.insert("ci".into(), None);
    let text = show_text(&view);
    assert!(text.contains("? not read"), "{text}");
    assert!(!text.contains("✗ unknown"), "{text}");
}

#[test]
fn show_keeps_folded_history_without_last_run_block() {
    let mut view = show_view(false);
    view.records = [(10, 900), (20, 450_489), (30, 900)]
        .into_iter()
        .map(|(second, duration_ms)| {
            let mut run = scheduled(second, LoopRunResult::Completed);
            run.duration_ms = Some(duration_ms);
            run.check = Some(check(Some(0), ""));
            run
        })
        .collect();
    let text = show_text(&view);
    assert!(text.contains("HISTORY (newest first)"), "{text}");
    assert!(
        text.contains("✓ ok ×3") && text.contains("900ms–7m") && text.contains("over 20s"),
        "{text}"
    );
    assert!(!text.contains("LAST RUN"), "{text}");

    view.records.truncate(1);
    let text = show_text(&view);
    assert!(text.contains("HISTORY (newest first)"), "{text}");
    assert!(!text.contains("LAST RUN"), "{text}");
}

#[test]
fn show_header_places_running_stop_and_backlog_lines_before_condition_terms() {
    use rimz::config::OverlapPolicy;
    let cases = [
        (
            OverlapPolicy::Coalesce,
            1,
            5,
            "  6 fires waiting · one run follows when the active run ends",
        ),
        (
            OverlapPolicy::Queue,
            3,
            0,
            "  3 fires queued (limit 10) · each runs in turn when the active run ends",
        ),
        (
            OverlapPolicy::Replace,
            1,
            0,
            "  1 fire waiting · one run follows when the active run ends · stopping pid 77",
        ),
    ];
    let actual = cases.map(|(policy, count, absorbed, _)| {
        let mut view = show_view(false);
        view.entry.repeat = true;
        view.status = attention::Status::Running;
        let mut completed = scheduled(20, LoopRunResult::Completed);
        completed.duration_ms = Some(10);
        view.records = vec![completed];
        view.entry.overlap = Some(policy);
        view.entry.overlap_limit = (policy == OverlapPolicy::Queue).then_some(10);
        view.in_progress = Some(InProgress::Locked(InFlightRun {
            holder: None,
            run: None,
        }));
        let triggers = vec![
            serde_json::json!({
                "arrived_at": "2026-01-01T00:00:00Z", "signal": null, "absorbed": absorbed
            });
            count
        ];
        let stopping = (policy == OverlapPolicy::Replace).then_some(schedule::backlog::StopMark {
            pid: 77,
            started_at: Timestamp::from_second(0).unwrap(),
            cause: schedule::backlog::StopCause::Replace,
        });
        view.backlog = Some(
            serde_json::from_value(serde_json::json!({
                "triggers": triggers, "stopping": stopping
            }))
            .unwrap(),
        );
        show_text(&view)
            .lines()
            .take_while(|line| !line.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    });
    let expected = cases.map(|(_, _, _, waiting)| {
        vec![
            "sweep · ▸ running".to_owned(),
            "  runs true".to_owned(),
            "  when pr=open && ci=passed · running (timeout 1m) · previous 1m ago, took 10ms"
                .to_owned(),
            "  → stop it: rimz loop stop sweep".to_owned(),
            waiting.to_owned(),
            "    pr=open     ✓ open".to_owned(),
            "    ci=passed   ? not checked yet".to_owned(),
        ]
    });
    assert_eq!(actual, expected);
}

#[test]
fn empty_history_hints_only_for_clock_triggers() {
    for entry in [
        TaskEntry {
            when: Some(vec!["pr=open".into()]),
            ..Default::default()
        },
        TaskEntry {
            signal: Some("ci.failed".into()),
            ..Default::default()
        },
        TaskEntry {
            watch: Some(rimz::config::WatchSpec::Command("true".into())),
            ..Default::default()
        },
        TaskEntry {
            cron: Some("0 * * * *".into()),
            ..Default::default()
        },
    ] {
        let mut out = Vec::new();
        write_empty_history(&mut out, "sweep", Some(&entry), true).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text.contains("try `rimz loop fire sweep`"),
            entry.cron.is_some(),
            "{text}"
        );
        assert!(text.starts_with("no runs recorded"), "{text}");

        let mut suppressed = Vec::new();
        write_empty_history(&mut suppressed, "sweep", Some(&entry), false).unwrap();
        assert_eq!(String::from_utf8(suppressed).unwrap(), "no runs recorded\n");
    }

    let now_secs = 1_700_000_000;
    for (status, expect_hint) in [
        (attention::Status::Ok, true),
        (attention::Status::Waiting, true),
        (
            attention::Status::Paused {
                until: Timestamp::from_second(now_secs + 3600).unwrap(),
            },
            false,
        ),
        (attention::Status::NeedsTrust("task:job new".into()), false),
        (
            attention::Status::Late {
                missed: 3,
                capped: false,
                floor: Timestamp::from_second(now_secs - 10_800).unwrap(),
            },
            false,
        ),
        (
            attention::Status::NoRoom(attention::NoRoomKind::Clock),
            false,
        ),
        (attention::Status::Off, false),
    ] {
        let mut view = cron_show_view("job", "0 * * * *", now_secs);
        view.status = status;
        let text = show_text(&view);
        assert_eq!(
            text.contains("try `rimz loop fire job`"),
            expect_hint,
            "{text}"
        );
        assert!(text.contains("no runs recorded"), "{text}");
    }
}

#[test]
fn empty_delivery_history_names_the_wake_target_without_a_fire_hint() {
    for trigger in ["clock", "signal", "watch"] {
        let entry = TaskEntry {
            wait: Some(TaskTarget {
                kind: rimz::ids::AgentKind::new_unchecked("claude"),
                session: "sess-planner".into(),
                handle: "@planner#topic".into(),
            }),
            fire_at: (trigger == "clock").then(|| "2030-01-01T00:00:00Z".parse().unwrap()),
            signal: (trigger == "signal").then(|| "ci.failed".into()),
            watch: (trigger == "watch").then(|| rimz::config::WatchSpec::Command("true".into())),
            ..TaskEntry::default()
        };
        let mut out = Vec::new();
        write_empty_history(&mut out, "wake", Some(&entry), true).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "wakes @planner#topic; not fired yet\n",
            "{trigger}"
        );
    }
}

#[test]
fn condition_write_show_indents_and_aligns_terms_and_leaves_explain_compact() {
    let expr =
        rimz::harness::when::WhenExpr::parse(&["pr=open && !ci=pending,failed".into()]).unwrap();
    let reading = crate::cli::wake_view::ConditionReading {
        verdict: rimz::harness::when::Verdict {
            truth: Some(false),
            readings: BTreeMap::from([
                ("pr".into(), Some("open".into())),
                ("ci".into(), Some("failed".into())),
            ]),
            unread: Default::default(),
        },
        unread: Default::default(),
        resets: BTreeMap::new(),
    };
    let mut aligned = Vec::new();
    condition::write_terms_indented(
        &mut aligned,
        &expr,
        &reading,
        &jiff::tz::TimeZone::UTC,
        "    ",
        true,
    )
    .unwrap();
    let aligned = anstream::adapter::strip_str(std::str::from_utf8(&aligned).unwrap()).to_string();
    assert_eq!(
        aligned,
        "    pr=open              ✓ open\n    !ci=pending,failed   · failed\n"
    );
    let mut compact = Vec::new();
    condition::write_terms(&mut compact, &expr, &reading, &jiff::tz::TimeZone::UTC).unwrap();
    let compact = anstream::adapter::strip_str(std::str::from_utf8(&compact).unwrap()).to_string();
    assert_eq!(
        compact,
        "  pr=open   ✓ open\n  !ci=pending,failed   · failed\n"
    );
}

#[test]
fn watch_timeout_is_a_check_in() {
    let mut view = show_view(false);
    view.entry.watch = Some(rimz::config::WatchSpec::Command("true".into()));
    view.entry.timeout = Some("5m".into());
    let text = show_text(&view);
    assert!(
        text.contains("check-in 5m") && !text.contains("timeout 5m"),
        "{text}"
    );
}

#[test]
fn logs_name_signal_or_manual_trigger() {
    let mut row = record(10, LoopRunResult::Completed);
    row.signal = Some(run_log::SignalRecord {
        name: "ci.failed".parse().unwrap(),
        payload: serde_json::Map::new(),
    });
    for (mode, trigger) in [
        (LoopRunMode::Scheduled, "signal ci.failed"),
        (LoopRunMode::Manual, "manual"),
    ] {
        row.mode = Some(mode);
        let text = logs_text(std::slice::from_ref(&row), 10, false);
        assert!(text.lines().next().unwrap().contains(trigger), "{text}");
    }
}

#[test]
fn show_fanout_header_precedes_worktrees_and_has_no_subscriptions_section() {
    let mut view = show_view(true);
    view.entry.repeat = true;
    view.status = attention::Status::Failing("launch failed".into());
    let text = show_text(&view);
    assert_eq!(text.lines().next(), Some("sweep · ✗ failing"), "{text}");
    assert!(text.contains("runs true · in each worktree"), "{text}");
    let sections = [
        "WORKTREES (2 owned · 2 launched)",
        "HISTORY (newest first)",
        "from ~/.rimz/loop.toml",
    ];
    let positions = sections.map(|section| text.find(section).expect(section));
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{text}");
    assert!(!text.contains("SUBSCRIPTIONS"), "{text}");
    assert!(!text.contains("AGENT RUNS"), "{text}");
    assert_eq!(text.matches("fired · no run yet").count(), 2, "{text}");
    assert!(
        !text.contains("LAUNCHES") && !text.contains("condition:"),
        "{text}"
    );
    assert!(
        !text.contains("/repo/newer") && !text.contains("1970-"),
        "{text}"
    );
}

fn worktree_view() -> ShowView {
    use schedule::fanout::{CheckoutCondition, CheckoutState};
    let mut view = show_view(true);
    view.now_zoned = Timestamp::from_second(3600)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let verdict = |pr: Option<&str>, ci: Option<&str>| rimz::harness::when::Verdict {
        truth: match (pr, ci) {
            (_, Some(ci)) if ci != "passed" => Some(false),
            (Some(pr), _) if pr != "open" => Some(false),
            (Some(_), Some(_)) => Some(true),
            _ => None,
        },
        readings: BTreeMap::from([
            ("pr".into(), pr.map(str::to_owned)),
            ("ci".into(), ci.map(str::to_owned)),
        ]),
        unread: Default::default(),
    };
    let since = Timestamp::from_second(3480).unwrap();
    view.worktrees = [
        (
            "running",
            CheckoutState::Launched {
                at: Timestamp::from_second(3599).unwrap(),
            },
        ),
        (
            "waiting-many",
            CheckoutState::Waiting {
                verdict: verdict(None, Some("failed")),
            },
        ),
        (
            "waiting-one",
            CheckoutState::Waiting {
                verdict: verdict(Some("open"), Some("failed")),
            },
        ),
        (
            "holding",
            CheckoutState::Holding {
                since,
                hold: Duration::from_secs(180),
                verdict: verdict(Some("open"), Some("passed")),
            },
        ),
        (
            "blocked",
            CheckoutState::Ready {
                since,
                verdict: verdict(Some("open"), Some("passed")),
            },
        ),
        (
            "ready",
            CheckoutState::Ready {
                since,
                verdict: verdict(Some("open"), Some("passed")),
            },
        ),
    ]
    .map(|(name, state)| CheckoutCondition {
        checkout: format!("/repo/{name}").into(),
        name: name.into(),
        state,
    })
    .into();
    let mut refusal = record(1800, LoopRunResult::TakeoverBlocked);
    refusal.checkout = Some("/repo/blocked".into());
    refusal.error = Some("@busy is working".into());
    view.records = vec![refusal];
    with_runs(
        &mut view,
        &[
            ("newer", "failed", 3480),
            ("paused", "done", 3480),
            ("success", "done", 3500),
            ("ended", "canceled", 3480),
            ("older", "gone", 10),
        ],
    );
    view
}

#[test]
fn worktree_rows_sharing_a_rank_sort_by_name_from_every_input_order() {
    let launched = |name: &str, second: i64| CheckoutCondition {
        checkout: format!("/repo/{name}").into(),
        name: name.into(),
        state: CheckoutState::Launched {
            at: Timestamp::from_second(second).unwrap(),
        },
    };
    // All blocked, so all rank 0: the newer launch is named `z`, the older `a`,
    // and a ready row `m` sits between them by name. Ordering the two launches
    // by time and each against `m` by name is a cycle, which the sort panics on.
    let conditions = [
        launched("z", 20),
        launched("a", 10),
        CheckoutCondition {
            checkout: "/repo/m".into(),
            name: "m".into(),
            state: CheckoutState::Ready {
                since: Timestamp::from_second(5).unwrap(),
                verdict: Verdict {
                    truth: Some(true),
                    readings: BTreeMap::new(),
                    unread: BTreeMap::new(),
                },
            },
        },
    ];
    let row = |condition| WorktreeRow {
        condition,
        blocked: Some((
            Timestamp::from_second(30).unwrap(),
            CheckoutRefusals {
                count: 1,
                reason: "@busy is working",
                active_since: None,
            },
        )),
        run: None,
        armed: 0,
        short: Vec::new(),
        capacity: None,
    };
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let mut rows = order.map(|index| row(&conditions[index]));
        sort_worktree_rows(&mut rows);
        let names = rows
            .iter()
            .map(|row| row.condition.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["a", "m", "z"], "input order {order:?}");
    }
}

#[test]
fn show_worktrees_fresh_hold_renders_zero_elapsed() {
    let mut view = worktree_view();
    let row = view
        .worktrees
        .iter_mut()
        .find(|row| row.name == "holding")
        .unwrap();
    let CheckoutState::Holding { since, .. } = &mut row.state else {
        panic!("holding fixture must carry a hold");
    };
    *since = view.now_zoned.timestamp();
    let text = show_text(&view);
    assert!(text.contains("holding 0s/3m"), "{text}");
}

#[test]
fn worktrees_repeated_key_readings_have_no_leaf_glyph() {
    let mut view = worktree_view();
    view.entry.when = Some(vec!["pr=open || pr=merged && ci=passed".into()]);
    view.timing = schedule::TaskTiming::evaluate(
        schedule::TaskShape::compile("sweep", &view.entry).trigger(),
        view.source,
        None,
        None,
        None,
        &view.now_zoned,
    );
    view.room_is_open = true;
    view.worktrees.retain(|row| row.name == "ready");
    let CheckoutState::Ready { verdict, .. } = &mut view.worktrees[0].state else {
        panic!("ready fixture must carry a verdict");
    };
    verdict.readings.insert("pr".into(), Some("merged".into()));
    let text = show_text(&view);
    let row = text
        .lines()
        .find(|line| line.starts_with("  ready "))
        .unwrap();
    assert!(
        row.contains("merged") && !row.contains("✗ merged") && !row.contains("✓ merged"),
        "{text}"
    );
    assert!(row.contains("✓ passed"), "{text}");
}

#[test]
fn negated_leaf_glyphs_and_short_read_through_the_negation() {
    let mut view = worktree_view();
    view.entry.when = Some(vec!["pr=open && !ci=pending,failed".into()]);
    view.timing = schedule::TaskTiming::evaluate(
        schedule::TaskShape::compile("sweep", &view.entry).trigger(),
        view.source,
        None,
        None,
        None,
        &view.now_zoned,
    );
    view.room_is_open = true;
    view.worktrees.retain(|row| row.name == "ready");
    let ready_row = |view: &ShowView| {
        let text = show_text(view);
        assert!(
            text.lines()
                .any(|line| line.contains("WORKTREE ") && line.contains("!ci")),
            "{text}"
        );
        text.lines()
            .find(|line| line.starts_with("  ready "))
            .unwrap()
            .to_owned()
    };
    let short =
        |view: &ShowView| serde_json::to_value(worktrees_json(view)).unwrap()[0]["short"].clone();
    let row = ready_row(&view);
    assert!(row.contains("✓ open") && row.contains("✓ passed"), "{row}");
    assert_eq!(short(&view), serde_json::json!([]));

    let CheckoutState::Ready { verdict, .. } = &mut view.worktrees[0].state else {
        panic!("ready fixture must carry a verdict");
    };
    verdict.readings.insert("ci".into(), Some("failed".into()));
    let row = ready_row(&view);
    assert!(
        row.contains("· failed") && !row.contains("✗ failed"),
        "{row}"
    );
    assert_eq!(short(&view), serde_json::json!(["ci"]));

    let CheckoutState::Ready { verdict, .. } = &mut view.worktrees[0].state else {
        panic!("ready fixture must carry a verdict");
    };
    verdict.readings.insert("ci".into(), None);
    verdict.unread.insert(
        "ci".into(),
        "probed before the last fire or first sight".into(),
    );
    let row = ready_row(&view);
    assert!(
        row.contains("? probed before the last fire or first sight"),
        "{row}"
    );
    assert_eq!(
        short(&view),
        serde_json::json!(["ci"]),
        "a stale probe blocks"
    );
    let CheckoutState::Ready { verdict, .. } = &mut view.worktrees[0].state else {
        panic!("ready fixture must carry a verdict");
    };
    verdict.readings.insert("ci".into(), Some("failed".into()));
    verdict.unread.clear();

    let expr =
        rimz::harness::when::WhenExpr::parse(&["pr=open && !ci=pending,failed".into()]).unwrap();
    let CheckoutState::Ready { verdict, .. } = &view.worktrees[0].state else {
        panic!("ready fixture must carry a verdict");
    };
    let terms = |verdict: &rimz::harness::when::Verdict| {
        let reading = crate::cli::wake_view::ConditionReading {
            unread: verdict.unread_reasons(&expr, &view.entry.run_dir(), None, None),
            verdict: verdict.clone(),
            resets: BTreeMap::new(),
        };
        let mut out = Vec::new();
        super::super::condition::write_terms(&mut out, &expr, &reading, &jiff::tz::TimeZone::UTC)
            .unwrap();
        out
    };
    let out = terms(verdict);
    assert_eq!(
        anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string(),
        "  pr=open   ✓ open\n  !ci=pending,failed   · failed\n"
    );
    let mut unread = verdict.clone();
    unread.readings.insert("ci".into(), None);
    let out = terms(&unread);
    assert!(
        anstream::adapter::strip_str(&String::from_utf8(out).unwrap())
            .to_string()
            .contains("!ci=pending,failed   ? readings paused (room closed)")
    );
    unread.readings.insert("pr".into(), None);
    let out = terms(&unread);
    assert!(
        anstream::adapter::strip_str(&String::from_utf8(out).unwrap())
            .to_string()
            .contains("pr=open   ? readings paused (room closed)")
    );
}

#[test]
fn a_window_reset_sits_only_beside_the_unmet_term_on_its_key() {
    let expr =
        rimz::harness::when::WhenExpr::parse(&["window.5h.left>=20 && window.5h.left<=60".into()])
            .unwrap();
    let reading = crate::cli::wake_view::ConditionReading {
        unread: BTreeMap::new(),
        verdict: Verdict {
            truth: Some(false),
            readings: BTreeMap::from([("window.5h.left".into(), Some("10".into()))]),
            unread: BTreeMap::new(),
        },
        resets: BTreeMap::from([(
            "window.5h.left".into(),
            "2099-06-15T12:00:00Z".parse().unwrap(),
        )]),
    };
    let mut out = Vec::new();
    super::super::condition::write_terms(&mut out, &expr, &reading, &jiff::tz::TimeZone::UTC)
        .unwrap();
    assert_eq!(
        anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string(),
        "  window.5h.left>=20   · 10 (resets 2099-06-15 12:00)\n  window.5h.left<=60   ✓ 10\n"
    );
}

#[test]
fn worktrees_order_counts_terms_and_fold_lines() {
    let view = worktree_view();
    let text = show_text(&view);
    assert!(
        text.contains(
            "WORKTREES (11 owned · 1 blocked · 1 ready · 1 holding · 2 waiting · 6 launched)"
        ),
        "{text}"
    );
    let table = text
        .split("WORKTREES")
        .nth(1)
        .unwrap()
        .split("HISTORY")
        .next()
        .unwrap();
    let positions = [
        "  blocked ",
        "  ready ",
        "  holding ",
        "  running ",
        "  newer ",
    ]
    .map(|name| table.find(name).expect(name));
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{text}");
    assert!(table.contains("ready · blocked 30m ago"), "{text}");
    assert!(table.contains("holding 2m/3m"), "{text}");
    let header = table
        .lines()
        .find(|line| line.contains("WORKTREE "))
        .unwrap();
    assert!(
        header.find("pr").unwrap() < header.find("ci").unwrap(),
        "{text}"
    );
    assert!(
        table.contains("2  waiting: ci=failed")
            && !table.contains("  waiting-many ")
            && !table.contains("  waiting-one "),
        "{text}"
    );
    let blocked = table
        .lines()
        .find(|line| line.starts_with("  blocked "))
        .unwrap();
    assert!(
        blocked.contains("@busy is working") && !blocked.contains("✓"),
        "{text}"
    );
    let launched = table
        .lines()
        .find(|line| line.starts_with("  newer "))
        .unwrap();
    assert!(
        launched.contains(&format!("{}  failed · gate", tail_of(&view, "newer")))
            && !launched.contains("✓"),
        "{text}"
    );
    let fired = table
        .lines()
        .find(|line| line.starts_with("  running "))
        .unwrap();
    assert!(fired.contains("fired · no run yet"), "{text}");
    let success_id = run_of(&view, "success");
    let expected_fold = format!(
        "4  launched: 2 done · 1 canceled · 1 gone · newest success wf_…{} 1m ago",
        &success_id[success_id.len() - 4..]
    );
    assert!(table.contains(&expected_fold), "{text}");
    assert!(
        table.contains("→ all worktrees: rimz loop show sweep --all"),
        "{text}"
    );
    assert!(
        header.find("RUN").unwrap() < header.find("REASON").unwrap(),
        "{text}"
    );
    assert!(
        ["ended", "older", "paused", "success"]
            .iter()
            .all(|name| !table.contains(&format!("  {name} "))),
        "{text}"
    );
}

#[test]
fn worktrees_all_unfolds_launched_rows() {
    let mut view = worktree_view();
    view.all = true;
    view.room_is_open = true;
    let text = show_text(&view);
    assert!(text.contains("WORKTREES"), "{text}");
    let table = text
        .split("WORKTREES")
        .nth(1)
        .unwrap()
        .split("HISTORY")
        .next()
        .unwrap();
    assert!(!table.contains("→ all worktrees:"), "{text}");
    let many = table
        .lines()
        .find(|line| line.starts_with("  waiting-many "))
        .expect("unfolded waiting row");
    assert!(
        many.contains("? not checked yet") && many.contains("· failed"),
        "{text}"
    );
    assert!(
        table.find("  waiting-many ").unwrap() < table.find("  waiting-one ").unwrap(),
        "{text}"
    );
    assert!(
        table.find("  waiting-one ").unwrap() < table.find("  success ").unwrap()
            && table.find("  success ").unwrap() < table.find("  ended ").unwrap()
            && table.find("  ended ").unwrap() < table.find("  paused ").unwrap()
            && table.find("  paused ").unwrap() < table.find("  older ").unwrap(),
        "{text}"
    );
    assert!(
        table.contains(&format!("{}  canceled", tail_of(&view, "ended"))),
        "{text}"
    );
    for row in &view.worktrees {
        assert!(table.contains(&format!("  {} ", row.name)), "{text}");
    }
    assert!(
        table
            .lines()
            .any(|line| line.contains("RUN") && line.ends_with("REASON")),
        "{text}"
    );
    assert!(
        table
            .lines()
            .any(|line| line.starts_with("  blocked ") && line.contains("@busy")),
        "{text}"
    );
    assert!(!table.contains("ci and pr readings come"), "{text}");
}

#[test]
fn show_single_checkout_condition_follows_header_and_keeps_subscriptions() {
    let mut view = show_view(false);
    view.status = attention::Status::Failing("launch failed".into());
    let text = show_text(&view);
    assert_eq!(text.lines().next(), Some("sweep · ✗ failing"), "{text}");
    assert!(text.contains("  when pr=open && ci=passed"), "{text}");
    assert!(text.contains("    pr=open     ✓ open\n"), "{text}");
    assert!(
        text.find("HISTORY").unwrap() < text.find("SUBSCRIPTIONS").unwrap(),
        "{text}"
    );
    assert!(
        text.find("SUBSCRIPTIONS").unwrap() < text.find("from ~/.rimz/loop.toml").unwrap(),
        "{text}"
    );
}

#[test]
fn worktrees_launched_fold_counts_only_folded_runs() {
    let view = worktree_view();
    let text = show_text(&view);
    let success_id = run_of(&view, "success");
    let expected_fold = format!(
        "4  launched: 2 done · 1 canceled · 1 gone · newest success wf_…{} 1m ago",
        &success_id[success_id.len() - 4..]
    );
    assert!(text.contains(&expected_fold), "{text}");
}

#[test]
fn worktrees_reason_cell_clips_to_terminal_width() {
    use unicode_width::UnicodeWidthStr;
    let mut view = worktree_view();
    view.all = true;
    view.width = Some(80);
    view.worktrees.retain(|row| row.name == "blocked");
    view.records[0].error = Some("A long refusal paragraph. ".repeat(20));
    let text = show_text(&view);
    let row = text
        .lines()
        .find(|line| line.starts_with("  blocked "))
        .unwrap();
    assert!(row.width() <= 80 && row.ends_with('…'), "{text}");
}

#[test]
fn worktrees_columns_follow_rendered_rows() {
    let mut view = worktree_view();
    let text = show_text(&view);
    let launched = text
        .lines()
        .find(|line| line.starts_with("  newer "))
        .unwrap();
    assert!(
        launched.contains(&format!("{}  failed", tail_of(&view, "newer")))
            && !launched.contains("armed"),
        "{text}"
    );
    view.worktrees.retain(|row| row.name == "ready");
    let text = show_text(&view);
    let header = text
        .lines()
        .find(|line| line.contains("WORKTREE "))
        .unwrap();
    assert!(
        !header.contains("RUN") && !header.contains("REASON"),
        "{text}"
    );
    assert!(!text.contains("→ reasons and runs:"), "{text}");
}

#[test]
fn worktrees_json_does_not_change_under_all() {
    let mut view = worktree_view();
    let json = serde_json::to_value(worktrees_json(&view)).unwrap();
    view.all = true;
    assert_eq!(serde_json::to_value(worktrees_json(&view)).unwrap(), json);
}

#[test]
fn worktrees_json_preserves_the_full_accepted_hold_duration() {
    let mut view = show_view(true);
    view.entry.hold = Some(format!("{}s", u64::MAX));
    let parsed = schedule::parse_trigger(&view.name, &view.entry).unwrap();
    let schedule::Trigger::Condition {
        hold: Some(hold), ..
    } = parsed.trigger
    else {
        panic!("accepted condition hold");
    };
    view.worktrees = vec![schedule::fanout::CheckoutCondition {
        checkout: "/repo/holding".into(),
        name: "holding".into(),
        state: schedule::fanout::CheckoutState::Holding {
            since: view.now_zoned.timestamp(),
            hold,
            verdict: rimz::harness::when::Verdict {
                truth: Some(true),
                readings: BTreeMap::new(),
                unread: Default::default(),
            },
        },
    }];
    let serialized = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        serde_json::to_string(&worktrees_json(&view))
    }));
    assert!(
        serialized.is_ok(),
        "an accepted hold must serialize without panicking"
    );
    #[derive(serde::Deserialize)]
    struct HoldJson {
        hold_ms: u128,
    }
    let rows: Vec<HoldJson> = serde_json::from_str(&serialized.unwrap().unwrap()).unwrap();
    assert_eq!(rows[0].hold_ms, hold.as_millis());
}

#[test]
fn show_no_limits_omits_throttle_and_load() {
    let text = show_text(&show_view(true));
    assert!(
        !text.contains("throttle:") && !text.contains("load:"),
        "{text}"
    );
    assert!(!text.contains("THROTTLE"), "{text}");
}

fn refusal(second: i64, checkout: &str, reason: &str) -> LoopRunRecord {
    let mut row = scheduled(second, LoopRunResult::TakeoverBlocked);
    row.checkout = Some(PathBuf::from(checkout));
    row.error = Some(reason.into());
    row
}

#[test]
fn takeover_refusals_fold_alternating_checkouts_with_latest_reason_and_oldest_age() {
    let records = [
        refusal(10, "/repo/alpha", "@old is working"),
        refusal(20, "/repo/beta", "@beta is waiting on you"),
        refusal(70, "/repo/alpha", "@alpha is compacting"),
        refusal(80, "/repo/beta", "@beta is working"),
    ];
    let text = runs_table(&records, 10);
    assert_eq!(text.matches("○ takeover blocked ×2").count(), 2, "{text}");
    assert!(
        text.contains("beta · @beta is working · since 1m ago"),
        "{text}"
    );
    assert!(
        text.contains("alpha · @alpha is compacting · since 1m ago"),
        "{text}"
    );
    assert!(
        text.find("beta ·").unwrap() < text.find("alpha ·").unwrap(),
        "{text}"
    );
    assert!(text.contains("HISTORY (newest first)"), "{text}");
    assert!(!text.contains("/repo/") && !text.contains("@old"), "{text}");
    let limited = runs_table(&records, 1);
    assert!(
        limited.contains("1 of 2 rows") && limited.contains("beta ·"),
        "{limited}"
    );
    assert!(!limited.contains("alpha ·"), "{limited}");
}

#[test]
fn takeover_refusal_folding_preserves_other_rows_and_overlap_counts() {
    let mut completed = scheduled(30, LoopRunResult::Completed);
    completed.checkout = Some("/repo/alpha".into());
    let alpha_overlap = |second| {
        let mut row = overlap(second);
        row.checkout = Some("/repo/alpha".into());
        row
    };
    let records = [
        alpha_overlap(5),
        refusal(10, "/repo/alpha", "@old is working"),
        completed,
        scheduled(40, LoopRunResult::Failed),
        scheduled(50, LoopRunResult::Failed),
        alpha_overlap(60),
        refusal(70, "/repo/alpha", "@new is waiting on you"),
        scheduled(80, LoopRunResult::Failed),
    ];
    let text = runs_table(&records, 10);
    assert_eq!(text.matches("takeover blocked ×1").count(), 2, "{text}");
    assert!(
        text.contains("alpha · @new is waiting on you · since 30s ago · 1 fire skipped"),
        "{text}"
    );
    assert!(
        text.contains("alpha · @old is working · since 1m ago · 1 fire skipped"),
        "{text}"
    );
    assert!(text.contains("✗ failed ×2"), "{text}");
    assert_eq!(text.matches("✗ failed").count(), 2, "{text}");
    assert!(text.contains("HISTORY (newest first)"), "{text}");
    let limited = runs_table(&records, 2);
    assert!(limited.contains("2 of 5 rows"), "{limited}");
}

#[test]
fn takeover_refusal_runs_have_separate_counts_and_ages_matching_current_block() {
    let mut launch = scheduled(30, LoopRunResult::Launched);
    launch.checkout = Some("/repo/alpha".into());
    launch.target = Some("@leader".into());
    let records = [
        refusal(10, "/repo/alpha", "@old is working"),
        refusal(20, "/repo/alpha", "@old is working"),
        launch,
        refusal(70, "/repo/alpha", "@new is working"),
        refusal(80, "/repo/alpha", "@new is working"),
        refusal(90, "/repo/alpha", "@new is working"),
    ];
    let text = runs_table(&records, 10);
    assert!(text.contains("○ takeover blocked ×3"), "{text}");
    assert!(text.contains("○ takeover blocked ×2"), "{text}");
    let newest = text
        .find("alpha · @new is working · since 30s ago")
        .unwrap();
    let launched = text.find("✓ launched").unwrap();
    let oldest = text.find("alpha · @old is working · since 1m ago").unwrap();
    assert!(newest < launched && launched < oldest, "{text}");
    assert!(text.contains("HISTORY (newest first)"), "{text}");
    let blocks = takeover_refusals(&records);
    let block = &blocks[Path::new("/repo/alpha")];
    assert_eq!(block.count, 3);
    assert_eq!(
        block.active_since,
        Some(Timestamp::from_second(70).unwrap())
    );
}

#[test]
fn takeover_refusal_run_ends_at_an_overlapped_fire_in_the_same_checkout() {
    let mut skipped = overlap(50);
    skipped.checkout = Some("/repo/alpha".into());
    let text = runs_table(
        &[
            refusal(10, "/repo/alpha", "@old is working"),
            refusal(20, "/repo/alpha", "@old is working"),
            skipped,
            refusal(70, "/repo/alpha", "@new is working"),
            refusal(80, "/repo/alpha", "@new is working"),
        ],
        10,
    );
    assert_eq!(text.matches("○ takeover blocked ×2").count(), 2, "{text}");
    assert!(
        text.contains("alpha · @new is working · since 30s ago · 1 fire skipped"),
        "{text}"
    );
    assert!(
        text.contains("alpha · @old is working · since 1m ago"),
        "{text}"
    );
    assert!(text.contains("HISTORY (newest first)"), "{text}");
}

#[test]
fn show_attention_warns_at_30m_only_for_current_unledgered_blocks() {
    let mut view = show_view(true);
    view.now_zoned = Timestamp::from_second(4000)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let mut cleared = scheduled(2100, LoopRunResult::Completed);
    cleared.checkout = Some("/repo/retried".into());
    let mut resolved = cleared.clone();
    resolved.checkout = Some("/repo/resolved".into());
    view.records = vec![
        scheduled(5, LoopRunResult::Launched),
        refusal(10, "/repo/retried", "@busy is working"),
        refusal(20, "/repo/resolved", "@busy is working"),
        refusal(30, "/repo/newer", "@busy is working"),
        cleared,
        resolved,
        refusal(2200, "/repo/alpha", "@busy is working"),
        refusal(2200, "/repo/beta", "@busy is working"),
        refusal(2260, "/repo/retried", "@busy is working"),
        refusal(3900, "/repo/alpha", "@busy is compacting"),
    ];
    view.worktrees.extend(
        ["alpha", "beta", "retried", "resolved"].map(|name| CheckoutCondition {
            checkout: format!("/repo/{name}").into(),
            name: name.into(),
            state: CheckoutState::Ready {
                since: Timestamp::from_second(2100).unwrap(),
                verdict: Verdict {
                    truth: Some(true),
                    readings: BTreeMap::from([
                        ("pr".into(), Some("open".into())),
                        ("ci".into(), Some("passed".into())),
                    ]),
                    unread: Default::default(),
                },
            },
        }),
    );
    let text = show_text(&view);
    assert_eq!(text.lines().next(), Some("sweep · ✓ ok"), "{text}");
    assert!(
        text.contains("  ! 2 ready but blocked over 30m: alpha, beta\n"),
        "{text}"
    );
    view.now_zoned = Timestamp::from_second(3940)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    assert!(!show_text(&view).contains("ready but blocked over 30m"));
}

#[test]
fn show_fanout_refusals_do_not_override_waiting_conditions() {
    let mut view = worktree_view();
    view.worktrees.retain(|row| row.name == "blocked");
    view.worktrees[0].state = CheckoutState::Waiting {
        verdict: Verdict {
            truth: Some(false),
            readings: BTreeMap::from([
                ("pr".into(), Some("open".into())),
                ("ci".into(), Some("failed".into())),
            ]),
            unread: Default::default(),
        },
    };
    let text = show_text(&view);
    assert!(text.contains("WORKTREES (1 owned · 1 waiting)"), "{text}");
    assert!(!text.contains("ready but blocked over 30m"), "{text}");
    assert!(text.contains("1  waiting: ci=failed"), "{text}");
    view.all = true;
    let expanded = show_text(&view);
    let row = expanded
        .lines()
        .find(|line| line.starts_with("  blocked "))
        .unwrap();
    assert!(
        row.contains("waiting") && row.contains("· failed"),
        "{expanded}"
    );
    let json = serde_json::to_value(worktrees_json(&view)).unwrap();
    assert_eq!(json[0]["state"], "waiting");
    assert!(json[0].get("blocked").is_none(), "{json}");
}

#[test]
fn show_fanout_unknown_is_a_state_of_its_own() {
    let mut view = worktree_view();
    view.worktrees.retain(|row| row.name == "blocked");
    view.worktrees[0].state = CheckoutState::Unknown {
        verdict: Verdict {
            truth: None,
            readings: BTreeMap::from([("pr".into(), Some("open".into())), ("ci".into(), None)]),
            unread: BTreeMap::from([("ci".into(), "forge lookup failing".into())]),
        },
    };
    let text = show_text(&view);
    assert!(text.contains("WORKTREES (1 owned · 1 unknown)"), "{text}");
    assert!(!text.contains("ready but blocked over 30m"), "{text}");
    assert!(
        text.contains("1  waiting: ci forge lookup failing"),
        "{text}"
    );
    view.all = true;
    let expanded = show_text(&view);
    let row = expanded
        .lines()
        .find(|line| line.starts_with("  blocked "))
        .unwrap();
    assert!(
        row.contains("unknown") && row.contains("forge lookup failing"),
        "{expanded}"
    );
    let json = serde_json::to_value(worktrees_json(&view)).unwrap();
    assert_eq!(json[0]["state"], "unknown");
    assert_eq!(json[0]["short"], serde_json::json!(["ci"]), "{json}");
}

#[test]
fn show_fanout_refusals_do_not_override_holding_conditions() {
    let mut view = worktree_view();
    view.worktrees.retain(|row| row.name == "holding");
    view.records = vec![refusal(1800, "/repo/holding", "@busy is working")];
    let text = show_text(&view);
    assert!(text.contains("WORKTREES (1 owned · 1 holding)"), "{text}");
    assert!(text.contains("holding 2m/3m"), "{text}");
    assert!(!text.contains("ready but blocked over 30m"), "{text}");
    let json = serde_json::to_value(worktrees_json(&view)).unwrap();
    assert_eq!(json[0]["state"], "holding");
    assert!(json[0].get("blocked").is_none(), "{json}");
}

#[test]
fn show_fanout_refusals_on_unowned_checkouts_do_not_warn() {
    let mut view = worktree_view();
    view.worktrees.retain(|row| row.name == "ready");
    let text = show_text(&view);
    assert!(!text.contains("ready but blocked over 30m"), "{text}");
    assert!(text.contains("WORKTREES (1 owned · 1 ready)"), "{text}");
    let json = serde_json::to_value(worktrees_json(&view)).unwrap();
    assert_eq!(json.as_array().unwrap().len(), 1);
    assert_eq!(json[0]["name"], "ready");
    assert!(json[0].get("blocked").is_none(), "{json}");

    view.entry.each_worktree = false;
    assert!(show_text(&view).contains("! 1 ready but blocked over 30m: blocked"));
}

#[test]
fn show_attention_names_a_checkout_ready_but_blocked() {
    let mut view = show_view(true);
    view.records = vec![
        refusal(-1800, "/repo/blocked", "@busy is working"),
        scheduled(20, LoopRunResult::Launched),
    ];
    view.worktrees.push(CheckoutCondition {
        checkout: "/repo/blocked".into(),
        name: "blocked".into(),
        state: CheckoutState::Ready {
            since: view.now_zoned.timestamp(),
            verdict: Verdict {
                truth: Some(true),
                readings: BTreeMap::new(),
                unread: Default::default(),
            },
        },
    });
    let text = show_text(&view);
    assert_eq!(text.lines().next(), Some("sweep · ✓ ok"), "{text}");
    assert!(
        text.contains("  ! 1 ready but blocked over 30m: blocked\n"),
        "{text}"
    );
    assert!(!text.contains("failed leader"), "{text}");
}

#[test]
fn true_condition_without_hold_renders_due() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join(".rimz/team")).unwrap();
    std::fs::write(
        root.path().join(".rimz/team/blackboard.md"),
        "Stage: Done\n",
    )
    .unwrap();
    let entry = TaskEntry {
        root: root.path().to_owned(),
        when: Some(vec!["team.stage=Done".to_owned()]),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        ..TaskEntry::default()
    };
    let parsed = schedule::parse_trigger("ready", &entry);
    let mut out = Vec::new();
    super::super::condition::write_receipt(&mut out, &entry, parsed.as_ref().unwrap()).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("now: due\n"));
    let now = Timestamp::now();
    let timing = schedule::TaskTiming::evaluate(
        &parsed,
        schedule::catalog::TaskSource::Config,
        None,
        Some(now),
        None,
        &now.to_zoned_datetime(jiff::tz::TimeZone::UTC),
    );
    let timing = super::super::condition::observe(("machine::ready", "ready"), &entry, timing, now);
    let mut out = Vec::new();
    super::super::condition::write_show(
        &mut out,
        "ready",
        &entry,
        &timing,
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert!(
        anstream::adapter::strip_str(&String::from_utf8(out).unwrap())
            .to_string()
            .contains("team.stage=Done   ✓ Done")
    );
}

#[test]
fn closed_room_forge_condition_shows_unknown_on_unread_keys() {
    let root = tempfile::tempdir().unwrap();
    let entry = TaskEntry {
        root: root.path().to_owned(),
        when: Some(vec!["!ci=failed".to_owned()]),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        ..TaskEntry::default()
    };
    let parsed = schedule::parse_trigger("forge", &entry);
    let now = Timestamp::now();
    let timing = schedule::TaskTiming::evaluate(
        &parsed,
        schedule::catalog::TaskSource::Config,
        None,
        Some(now),
        None,
        &now.to_zoned_datetime(jiff::tz::TimeZone::UTC),
    );
    let timing = super::super::condition::observe(("machine::forge", "forge"), &entry, timing, now);
    assert_eq!(
        timing.state().condition_label().as_deref(),
        Some("unknown · ci: unknown")
    );
    let mut out = Vec::new();
    super::super::condition::write_show(
        &mut out,
        "forge",
        &entry,
        &timing,
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert!(
        anstream::adapter::strip_str(&String::from_utf8(out).unwrap())
            .to_string()
            .contains("!ci=failed   ? readings paused (room closed)")
    );
}

fn record(second: i64, result: LoopRunResult) -> LoopRunRecord {
    LoopRunRecord {
        task_id: None,
        fire: None,
        kind: None,
        judge: Vec::new(),
        checkout: None,
        task: "wait".to_owned(),
        root: None,
        at: Timestamp::from_second(second).expect("timestamp"),
        result,
        mode: None,
        duration_ms: None,
        throttle_wait_ms: None,
        late_ms: None,
        holder: None,
        run_lock: None,
        absorbed: 0,
        error: None,
        check: None,
        watch: None,
        signal: None,
        condition: None,
        message_id: None,
        run_id: None,
        blocking_run: None,
        transcript_path: None,
        last_message: None,
        target: None,
        wakes: None,
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        acted: None,
    }
}

fn check(code: Option<i32>, output: &str) -> CheckRecord {
    CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: None,
        code,
        timed_out: false,
        output: output.to_owned(),
    }
}

#[test]
fn agent_check_skips_name_a_decline_without_changing_passed_labels() {
    let mut row = record(1, LoopRunResult::CheckSkipped);
    let mut check = check(Some(1), "No work.");
    check.agent = Some(serde_json::from_str(r#"{"profile":"haiku","kind":"claude","model":null,"verdict":{"pass":false,"reason":"No work."},"error":null,"cost_usd":0.02,"input_tokens":10,"output_tokens":5}"#).unwrap());
    row.check = Some(check);
    assert_eq!(check_skipped_label(&row), "judge declined");
    row.check
        .as_mut()
        .unwrap()
        .agent
        .as_mut()
        .unwrap()
        .verdict
        .as_mut()
        .unwrap()
        .pass = true;
    assert_eq!(check_skipped_label(&row), "judge passed");
}

fn overlap(second: i64) -> LoopRunRecord {
    let mut row = record(second, LoopRunResult::Overlapped);
    row.mode = Some(LoopRunMode::Scheduled);
    row.duration_ms = Some(0);
    row.holder = Some(RunLockInfo {
        pid: 42424,
        started_at: Timestamp::from_second(0).unwrap(),
    });
    row.error = Some("previous run still active — skipped".into());
    row
}

fn deferred(second: i64) -> LoopRunRecord {
    let mut row = overlap(second);
    row.result = LoopRunResult::Deferred;
    row.error = Some("previous run still active — waiting".into());
    row
}

fn old_deferred(second: i64) -> LoopRunRecord {
    let mut row = deferred(second);
    row.holder = None;
    row.error = Some(format!(
        "previous run still active (pid 42424, started {second}m ago) — waiting"
    ));
    row
}

fn scheduled(second: i64, result: LoopRunResult) -> LoopRunRecord {
    let mut row = record(second, result);
    row.mode = Some(LoopRunMode::Scheduled);
    row
}

fn runs_table(records: &[LoopRunRecord], limit: usize) -> String {
    let mut out = Vec::new();
    write_runs_table(
        &mut out,
        records,
        limit,
        Timestamp::from_second(100).unwrap(),
    )
    .unwrap();
    anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string()
}

fn logs_text(records: &[LoopRunRecord], limit: usize, failed: bool) -> String {
    let fires = records
        .iter()
        .filter(|record| record.result != LoopRunResult::SignalSkipped)
        .cloned()
        .collect::<Vec<_>>();
    let mut out = Vec::new();
    write_log_records(
        &mut out,
        None,
        &fires,
        &refused_fire_attribution(&fires),
        records
            .iter()
            .any(|record| record.result == LoopRunResult::SignalSkipped)
            .then_some(records),
        None,
        None,
        limit,
        failed,
    )
    .unwrap();
    anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string()
}

#[test]
fn logs_fold_at_lock_fires_into_their_recorded_tenures() {
    let first = run_lock_info(11, 0);
    let second = run_lock_info(22, 15);
    let records = [
        with_run_lock(scheduled(10, LoopRunResult::Completed), first),
        with_run_lock(scheduled(20, LoopRunResult::Completed), second),
        refused_by(deferred(30), first),
        refused_by(overlap(40), first),
    ];
    let text = logs_text(&records, 10, false);
    assert!(
        !text.contains("○ deferred") && !text.contains("○ overlapped"),
        "{text}"
    );
    let headers = text
        .lines()
        .filter(|line| line.starts_with("✓ completed"))
        .collect::<Vec<_>>();
    assert_eq!(headers.len(), 2, "{text}");
    assert!(
        headers[0].ends_with(" · 1 fire waited on it · 1 fire skipped, run already active"),
        "{text}"
    );
    assert!(!headers[1].contains("fire"), "{text}");
}

#[test]
fn logs_fold_legacy_fires_past_gates_and_onto_takeover_refusals() {
    let records = [
        deferred(10),
        overlap(20),
        scheduled(30, LoopRunResult::BudgetSkipped),
        scheduled(40, LoopRunResult::TakeoverBlocked),
        deferred(50),
        scheduled(60, LoopRunResult::Completed),
    ];
    let text = logs_text(&records, 10, false);
    assert!(
        !text.contains("○ deferred") && !text.contains("○ overlapped"),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.starts_with("○ takeover blocked")
                && line.ends_with(" · 1 fire waited on it · 1 fire skipped, run already active")),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line.starts_with("✓ completed")
            && line.ends_with(" · 1 fire waited on it")),
        "{text}"
    );
}

#[test]
fn logs_keep_spent_fires_as_plain_refusal_blocks() {
    let gone = run_lock_info(11, 0);
    let next = run_lock_info(22, 50);
    let mut records = [
        refused_by(deferred(10), gone),
        scheduled(20, LoopRunResult::BudgetSkipped),
        refused_by(overlap(30), gone),
        with_run_lock(scheduled(60, LoopRunResult::Completed), next),
    ];
    for row in &mut records {
        row.checkout = Some("/repo/alpha".into());
    }
    let text = logs_text(&records, 10, false);
    let headers = text
        .lines()
        .filter(|line| line.contains(" · "))
        .filter(|line| !line.starts_with(' '))
        .collect::<Vec<_>>();
    assert_eq!(headers.len(), 4, "{text}");
    for (header, label) in
        headers
            .iter()
            .zip(["deferred", "budget skipped", "overlapped", "completed"])
    {
        assert!(header.contains(&format!(" {label} · ")), "{text}");
    }
    assert!(
        !text.contains("waited on it") && !text.contains("run already active"),
        "{text}"
    );
    assert!(!text.contains('×'), "{text}");
}

#[test]
fn logs_fold_trailing_fires_in_place_only_with_the_same_holder() {
    let first = run_lock_info(11, 0);
    let other = run_lock_info(22, 0);
    let records = [
        refused_by(deferred(60), first),
        refused_by(deferred(120), first),
        refused_by(deferred(180), other),
        refused_by(deferred(240), other),
        scheduled(270, LoopRunResult::BudgetSkipped),
        refused_by(deferred(300), first),
    ];
    let text = logs_text(&records, 10, false);
    assert_eq!(text.matches("○ deferred").count(), 3, "{text}");
    assert_eq!(text.matches("○ deferred ×2").count(), 2, "{text}");
    assert!(text.starts_with("○ deferred ×2"), "{text}");
    assert!(text.contains(" · over 1m · scheduled\n"), "{text}");
    assert!(
        text.contains("holder: pid 11 · started 2m before the newest fire"),
        "{text}"
    );
    assert!(
        text.contains("holder: pid 22 · started 4m before the newest fire"),
        "{text}"
    );
    assert!(
        text.find("pid 22").unwrap() < text.find("○ budget skipped").unwrap()
            && text.find("○ budget skipped").unwrap() < text.rfind("○ deferred").unwrap(),
        "{text}"
    );
}

#[test]
fn logs_gate_refusals_and_lock_holding_at_lock_records_keep_their_counts() {
    let holder = run_lock_info(11, 0);
    for result in [LoopRunResult::ThrottleSkipped, LoopRunResult::Deferred] {
        let records = [
            refused_by(overlap(10), holder),
            refused_by(deferred(20), holder),
            with_run_lock(scheduled(30, result), holder),
        ];
        let text = logs_text(&records, 10, false);
        assert_eq!(
            text.lines().filter(|line| line.starts_with("○ ")).count(),
            1,
            "{text}"
        );
        assert!(
            text.lines()
                .next()
                .unwrap()
                .ends_with(" · 1 fire waited on it · 1 fire skipped, run already active"),
            "{text}"
        );
    }
}

#[test]
fn logs_fold_gate_refusals_but_keep_each_runs_output() {
    let mut records = ["old cap", "another cap", "new cap"]
        .into_iter()
        .enumerate()
        .map(|(index, reason)| {
            let mut row = scheduled(10 + index as i64 * 10, LoopRunResult::BudgetSkipped);
            row.error = Some(reason.into());
            row
        })
        .collect::<Vec<_>>();
    for result in [LoopRunResult::Completed, LoopRunResult::CheckSkipped] {
        for output in ["first output", "second output"] {
            let mut row = scheduled(40 + records.len() as i64 * 10, result);
            row.check = Some(check(Some(0), output));
            records.push(row);
        }
    }
    let text = logs_text(&records, 10, false);
    assert_eq!(text.matches("○ budget skipped").count(), 1, "{text}");
    assert!(
        text.contains("○ budget skipped ×3 ·") && text.contains(" · over 20s · scheduled"),
        "{text}"
    );
    assert!(
        text.contains("new cap") && !text.contains("old cap") && !text.contains("another cap"),
        "{text}"
    );
    assert_eq!(text.matches("✓ completed").count(), 2, "{text}");
    assert_eq!(text.matches("✓ check passed").count(), 2, "{text}");
    assert_eq!(text.matches("first output").count(), 2, "{text}");
    assert_eq!(text.matches("second output").count(), 2, "{text}");
}

#[test]
fn logs_fold_takeover_refusals_per_checkout_at_the_newest_position() {
    let records = [
        refusal(10, "/repo/alpha", "old blocker"),
        refusal(20, "/repo/beta", "beta blocker"),
        refusal(30, "/repo/alpha", "new blocker"),
    ];
    let text = logs_text(&records, 10, false);
    assert_eq!(text.matches("○ takeover blocked").count(), 2, "{text}");
    assert!(text.contains("○ takeover blocked ×2"), "{text}");
    assert!(
        text.find("beta blocker").unwrap() < text.find("new blocker").unwrap(),
        "{text}"
    );
    assert!(!text.contains("old blocker"), "{text}");
}

#[test]
fn logs_limit_counts_blocks_after_folding() {
    let records = [
        scheduled(10, LoopRunResult::Failed),
        scheduled(20, LoopRunResult::BudgetSkipped),
        scheduled(30, LoopRunResult::BudgetSkipped),
        scheduled(40, LoopRunResult::BudgetSkipped),
    ];
    let text = logs_text(&records, 2, false);
    assert!(text.starts_with("✗ failed"), "{text}");
    assert!(text.contains("○ budget skipped ×3"), "{text}");
}

#[test]
fn logs_failed_filter_keeps_waited_counts_before_limiting() {
    let records = [
        deferred(10),
        scheduled(20, LoopRunResult::Failed),
        scheduled(30, LoopRunResult::Completed),
        deferred(40),
        deferred(50),
        scheduled(60, LoopRunResult::Failed),
        scheduled(70, LoopRunResult::Completed),
    ];
    let text = logs_text(&records, 1, true);
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(
        text.starts_with("✗ failed") && text.ends_with(" · 2 fires waited on it\n"),
        "{text}"
    );
}

#[test]
fn logs_heard_records_keep_payloads_and_never_take_waited_counts() {
    let heard = |second, value| {
        let mut row = scheduled(second, LoopRunResult::SignalSkipped);
        row.signal = Some(run_log::SignalRecord {
            name: "ci.running".parse().unwrap(),
            payload: serde_json::from_value(serde_json::json!({"value": value})).unwrap(),
        });
        row
    };
    let records = [
        deferred(10),
        heard(20, 1),
        heard(30, 2),
        scheduled(40, LoopRunResult::Completed),
    ];
    let text = logs_text(&records, 10, false);
    assert!(!text.contains("○ deferred"), "{text}");
    assert_eq!(text.matches("○ heard").count(), 2, "{text}");
    assert!(
        text.contains("{\"value\":1}") && text.contains("{\"value\":2}"),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line.starts_with("✓ completed")
            && line.ends_with(" · 1 fire waited on it")),
        "{text}"
    );
    assert!(
        !text
            .lines()
            .any(|line| line.starts_with("○ heard") && line.contains("waited")),
        "{text}"
    );
}

#[test]
fn logs_heard_records_keep_append_order_when_gate_times_run_backwards() {
    let records = [
        scheduled(20, LoopRunResult::SignalSkipped),
        refusal(10, "/repo/alpha", "blocked after the heard signal"),
    ];
    let text = logs_text(&records, 10, false);
    assert!(text.starts_with("○ heard"), "{text}");
    assert!(
        text.find("○ heard").unwrap() < text.find("○ takeover blocked").unwrap(),
        "{text}"
    );
    let newest = logs_text(&records, 1, false);
    assert!(newest.starts_with("○ takeover blocked"), "{newest}");
    assert!(!newest.contains("○ heard"), "{newest}");
}

#[test]
fn logs_heard_records_follow_a_folded_blocks_newest_log_member_not_its_time() {
    let records = [
        refusal(30, "/repo/alpha", "earlier refusal"),
        scheduled(35, LoopRunResult::Completed),
        scheduled(40, LoopRunResult::SignalSkipped),
        refusal(10, "/repo/alpha", "later refusal"),
    ];
    let text = logs_text(&records, 10, false);
    assert!(text.starts_with("✓ completed"), "{text}");
    assert!(
        text.find("○ heard").unwrap() < text.find("○ takeover blocked ×2").unwrap(),
        "{text}"
    );
    let newest = logs_text(&records, 1, false);
    assert!(newest.starts_with("○ takeover blocked ×2"), "{newest}");
    assert!(!newest.contains("○ heard"), "{newest}");
}

#[test]
fn logs_heard_without_heard_records_matches_plain_logs_and_limits() {
    let records = [
        scheduled(30, LoopRunResult::Completed),
        scheduled(10, LoopRunResult::BudgetSkipped),
        scheduled(20, LoopRunResult::Failed),
    ];
    for limit in [10, 1] {
        let mut out = Vec::new();
        write_log_records(
            &mut out,
            None,
            &records,
            &refused_fire_attribution(&records),
            Some(&records),
            None,
            None,
            limit,
            false,
        )
        .unwrap();
        let text = anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string();
        assert_eq!(text, logs_text(&records, limit, false), "limit {limit}");
    }
}

#[test]
fn logs_limit_counts_trailing_blocks_instead_of_fire_records() {
    let mut passed = scheduled(10, LoopRunResult::Completed);
    passed.check = Some(check(Some(0), "l1\nl2\nl3\nl4\nl5\nl6\n"));
    let records = [passed, overlap(20), overlap(30)];
    assert!(logs_text(&records, 2, false).starts_with("✓ completed"));
}

#[test]
fn throttle_skip_is_a_refused_fire_with_a_visible_reason_and_a_waited_row_says_queued() {
    let mut skipped = record(0, LoopRunResult::ThrottleSkipped);
    skipped.error = Some("cpu pressure 41% ≥ 25%; held 30m".into());
    assert!(is_refused_fire(&skipped));
    let mut refused = record(0, LoopRunResult::LaunchRefused);
    refused.error = Some("maintenance window".into());
    assert!(is_refused_fire(&refused));

    let mut waited = record(0, LoopRunResult::Launched);
    waited.throttle_wait_ms = Some(192_000);
    let table = runs_table(std::slice::from_ref(&waited), 10);
    assert!(table.contains("queued 3m"), "{table}");
    waited.target = Some("@fixer".into());
    let table = runs_table(std::slice::from_ref(&waited), 10);
    assert!(table.contains("queued 3m · @fixer"), "{table}");
    waited.checkout = Some(PathBuf::from("/repo/lane"));
    let table = runs_table(std::slice::from_ref(&waited), 10);
    assert!(table.contains("lane · queued 3m · @fixer"), "{table}");
}

#[test]
fn a_late_one_shot_says_how_late_it_fired_beside_its_other_notes() {
    let mut late = record(0, LoopRunResult::Launched);
    late.late_ms = Some((2 * 86_400 + 3 * 3_600) * 1_000);
    assert!(runs_table(std::slice::from_ref(&late), 10).contains("fired 2d 3h late"));
    late.throttle_wait_ms = Some(192_000);
    late.target = Some("@fixer".into());
    assert!(
        runs_table(std::slice::from_ref(&late), 10)
            .contains("fired 2d 3h late · queued 3m · @fixer")
    );
    late.late_ms = Some(5 * 60_000);
    late.throttle_wait_ms = None;
    assert!(runs_table(std::slice::from_ref(&late), 10).contains("fired 5m late · @fixer"));
}

#[test]
fn show_runs_and_log_rows_say_how_late_a_one_shot_fired() {
    let mut late = scheduled(10, LoopRunResult::Completed);
    late.late_ms = Some((2 * 86_400 + 3 * 3_600) * 1_000);
    let runs = runs_table(std::slice::from_ref(&late), 10);
    assert!(runs.contains("fired 2d 3h late"), "{runs}");
    let logs = logs_text(std::slice::from_ref(&late), 10, false);
    assert!(
        logs.lines().next().unwrap().contains(" · fired 2d 3h late"),
        "{logs}"
    );
    let on_time = logs_text(&[scheduled(10, LoopRunResult::Completed)], 10, false);
    assert!(!on_time.contains("late"), "{on_time}");

    let records = [late.clone(), scheduled(20, LoopRunResult::Completed)];
    let runs = runs_table(&records, 10);
    assert_eq!(runs.matches("fired 2d 3h late").count(), 1, "{runs}");
    assert!(!runs.contains("×2"), "{runs}");
}

#[test]
fn checkout_without_a_note_has_no_trailing_separator() {
    let mut row = record(0, LoopRunResult::Launched);
    row.checkout = Some(PathBuf::from("/repo/lane"));
    let table = runs_table(std::slice::from_ref(&row), 10);
    assert!(
        table.lines().any(|line| line.trim_end().ends_with("lane")),
        "{table}"
    );
    row.target = Some("@fixer".into());
    let table = runs_table(std::slice::from_ref(&row), 10);
    assert!(table.contains("lane · @fixer"), "{table}");
}

#[test]
fn task_rules_use_action_specific_verbs() {
    let command = TaskAction::Shell(vec!["cargo".into(), "test".into()]);
    assert_eq!(task_run_rule(&command), "run `cargo test`");
    let wake = TaskAction::Deliver(TaskTarget {
        kind: rimz::ids::AgentKind::new_unchecked("claude"),
        session: "sess-planner".into(),
        handle: "@planner".to_owned(),
    });
    assert_eq!(task_run_rule(&wake), "wake @planner");
}

#[test]
fn spend_label_renders_today_last_and_cost_window() {
    let now = "2026-06-02T12:00:00Z[UTC]"
        .parse::<jiff::ZonedDateTime>()
        .unwrap();
    let mut records = Vec::new();
    for (second, cost) in [(1, 0.28), (2, 0.42)] {
        let mut run = record(second, LoopRunResult::Completed);
        run.at = now.timestamp() + jiff::SignedDuration::from_secs(second);
        run.cost_usd = Some(cost);
        records.push(run);
    }

    assert_eq!(
        spend_label(&records, &now).as_deref(),
        Some("$0.70 today · $0.42 last · ø $0.35 over 2 runs")
    );
    assert_eq!(spend_label(&[], &now), None);
}

#[test]
fn check_failure_line_uses_last_non_empty_failed_check_line() {
    let mut failed = record(10, LoopRunResult::Failed);
    failed.check = Some(CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: None,
        code: Some(127),
        timed_out: false,
        output: "ignored\n\nmissing command\n".to_owned(),
    });
    assert_eq!(
        check_failure_line(&failed).as_deref(),
        Some("missing command")
    );

    let mut passed = record(11, LoopRunResult::Completed);
    passed.check = Some(CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: None,
        code: Some(0),
        timed_out: false,
        output: "ok".to_owned(),
    });
    assert_eq!(check_failure_line(&passed), None);
}

#[test]
fn history_note_prefers_failed_check_output_then_error() {
    let mut failed = record(10, LoopRunResult::Failed);
    failed.check = Some(CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: None,
        code: Some(1),
        timed_out: false,
        output: "first\ncheck failed".to_owned(),
    });
    failed.error = Some("the command exited 1".to_owned());
    failed.last_message = Some("last message".to_owned());
    let table = runs_table(std::slice::from_ref(&failed), 10);
    assert!(
        table.contains("check failed") && !table.contains("the command exited 1"),
        "{table}"
    );

    failed.check = None;
    failed.error = Some("outer error\nignored detail".to_owned());
    let table = runs_table(std::slice::from_ref(&failed), 10);
    assert!(
        table.contains("outer error") && !table.contains("ignored detail"),
        "{table}"
    );
}

#[test]
fn run_status_names_check_skipped_outcomes() {
    let mut skipped = record(10, LoopRunResult::CheckSkipped);
    skipped.check = Some(CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: None,
        code: Some(0),
        timed_out: false,
        output: "ok".to_owned(),
    });
    let status = run_status(&skipped);
    assert_eq!(status.glyph, "✓");
    assert_eq!(status.label, "check passed");
    assert_eq!(status.style, ui::palette::good());

    skipped.check = Some(CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: None,
        code: Some(1),
        timed_out: false,
        output: "not yet".to_owned(),
    });
    let status = run_status(&skipped);
    assert_eq!(status.glyph, "○");
    assert_eq!(status.label, "check failed");
    assert_eq!(status.style, ui::palette::muted());

    skipped.check = Some(CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: None,
        code: None,
        timed_out: true,
        output: "too slow".to_owned(),
    });
    let status = run_status(&skipped);
    assert_eq!(status.glyph, "○");
    assert_eq!(status.label, "check timed out");
    assert_eq!(status.style, ui::palette::warn());

    assert_eq!(
        loop_result_mark(LoopRunResult::SurplusSkipped).style,
        ui::palette::muted()
    );
}

#[test]
fn run_result_marks_and_static_labels_cover_every_variant() {
    for (name, glyph, style) in [
        ("deferred", "○", ui::palette::muted()),
        ("replaced", "✗", ui::palette::alarm()),
    ] {
        let result = serde_json::from_value::<LoopRunResult>(serde_json::json!(name));
        assert!(result.is_ok(), "{name} must be a rendered history result");
        let result = result.unwrap();
        assert_eq!(loop_result_mark(result).glyph, glyph);
        assert_eq!(loop_result_mark(result).style, style);
        assert_eq!(result.label(), name);
    }
    let cases = [
        (
            LoopRunResult::CapacityHeld,
            "○",
            ui::palette::warn(),
            "capacity held",
        ),
        (
            LoopRunResult::Launched,
            "✓",
            ui::palette::good(),
            "launched",
        ),
        (
            LoopRunResult::SignalSkipped,
            "○",
            ui::palette::muted(),
            "skipped",
        ),
        (
            LoopRunResult::WorkflowSkipped,
            "○",
            ui::palette::muted(),
            "skipped",
        ),
        (
            LoopRunResult::Completed,
            "✓",
            ui::palette::good(),
            "completed",
        ),
        (
            LoopRunResult::Delivered,
            "✓",
            ui::palette::good(),
            "delivered",
        ),
        (LoopRunResult::Failed, "✗", ui::palette::alarm(), "failed"),
        (
            LoopRunResult::VerifyFailed,
            "✗",
            ui::palette::alarm(),
            "verify failed",
        ),
        (
            LoopRunResult::TimedOut,
            "✗",
            ui::palette::alarm(),
            "timed out",
        ),
        (
            LoopRunResult::BudgetExceeded,
            "✗",
            ui::palette::alarm(),
            "budget exceeded",
        ),
        (LoopRunResult::Errored, "✗", ui::palette::alarm(), "error"),
        (
            LoopRunResult::StartFailed,
            "✗",
            ui::palette::alarm(),
            "start failed",
        ),
        (LoopRunResult::Expired, "○", ui::palette::warn(), "expired"),
        (
            LoopRunResult::Canceled,
            "○",
            ui::palette::warn(),
            "canceled",
        ),
        (
            LoopRunResult::TargetGone,
            "○",
            ui::palette::warn(),
            "target gone",
        ),
        (
            LoopRunResult::Overlapped,
            "○",
            ui::palette::warn(),
            "overlapped",
        ),
        (
            LoopRunResult::BudgetSkipped,
            "○",
            ui::palette::warn(),
            "budget skipped",
        ),
        (
            LoopRunResult::SurplusSkipped,
            "○",
            ui::palette::muted(),
            "surplus skipped",
        ),
        (
            LoopRunResult::AccountSkipped,
            "○",
            ui::palette::warn(),
            "account skipped",
        ),
        (
            LoopRunResult::ThrottleSkipped,
            "○",
            ui::palette::warn(),
            "throttle skipped",
        ),
        (
            LoopRunResult::LaunchRefused,
            "○",
            ui::palette::warn(),
            "launch refused",
        ),
        (
            LoopRunResult::TakeoverBlocked,
            "○",
            ui::palette::warn(),
            "takeover blocked",
        ),
        (
            LoopRunResult::CheckSkipped,
            "○",
            ui::palette::muted(),
            "skipped",
        ),
    ];

    for (result, glyph, style, label) in cases {
        let mark = loop_result_mark(result);
        assert_eq!(mark.glyph, glyph, "{result:?}");
        assert_eq!(mark.style, style, "{result:?}");
        assert_eq!(result.label(), label, "{result:?}");
        if result != LoopRunResult::CheckSkipped {
            let status = run_status(&record(10, result));
            assert_eq!(status.glyph, glyph, "{result:?}");
            assert_eq!(status.style, style, "{result:?}");
            assert_eq!(
                status.label,
                if result == LoopRunResult::SignalSkipped {
                    "heard"
                } else {
                    label
                },
                "{result:?}"
            );
        }
    }
}

#[test]
fn signal_trigger_renders_matches_in_show_header() {
    let now = Timestamp::from_second(10_000).unwrap();
    let mut view = show_view(false);
    view.entry = TaskEntry {
        root: "/repo".into(),
        args: vec!["true".to_owned()],
        signal: Some("ci.failed".to_owned()),
        matches: Some(BTreeMap::from([(
            "branch".to_owned(),
            "feature".to_owned(),
        )])),
        ..TaskEntry::default()
    };
    view.timing = schedule::TaskTiming::evaluate(
        schedule::TaskShape::compile("task", &view.entry).trigger(),
        TaskSource::Config,
        None,
        None,
        None,
        &now.to_zoned_datetime(jiff::tz::TimeZone::UTC),
    );
    view.status = attention::Status::Waiting;
    view.now_zoned = now.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    view.records.clear();
    view.condition.clear();
    let show = show_text(&view);
    assert!(show.contains("sweep · ○ waiting\n"), "{show}");
    assert!(show.contains("  on ci.failed [branch=feature]"), "{show}");
}

#[test]
fn running_text_scales_its_elapsed_time_and_show_renders_running_header() {
    let now = Timestamp::from_second(100_000).unwrap();
    let holder = |age: i64| RunLockInfo {
        pid: 4_162_080,
        started_at: now - jiff::SignedDuration::from_secs(age),
    };
    for (age, text) in [
        (45, "▸ running 45s"),
        (190 * 60, "▸ running 3h"),
        (-5, "▸ running 0s"),
    ] {
        assert_eq!(running_text(Some(holder(age).started_at), now), text);
    }
    assert_eq!(running_text(None, now), "▸ running");
    let holderless = InFlightRun {
        holder: None,
        run: None,
    };
    assert_eq!(running_text_full(&holderless, now), "▸ running");

    let mut view = cron_show_view("task", "*/15 * * * *", 100_000);
    view.status = attention::Status::Running;
    view.in_progress = Some(InProgress::Locked(InFlightRun {
        holder: Some(holder(180)),
        run: None,
    }));
    let show = show_text(&view);
    assert!(show.starts_with("task · ▸ running\n"), "{show}");
    assert!(show.contains("running 3m of 30m timeout"), "{show}");
    assert!(show.contains("→ stop it: rimz loop stop task"), "{show}");
}

#[test]
fn a_run_in_progress_renders_running_status_elapsed_and_stop_only_when_running() {
    let lines = |status, in_progress| {
        let mut view = show_view(false);
        view.status = status;
        view.in_progress = in_progress;
        show_text(&view)
            .lines()
            .take_while(|line| !line.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let idle = lines(attention::Status::Failing("launch failed".into()), None);
    assert_eq!(idle[0], "sweep · ✗ failing", "{idle:?}");
    assert!(
        !idle.iter().any(|line| line.contains("loop stop")),
        "{idle:?}"
    );
    let since = Timestamp::from_second(70).unwrap();
    let executing = lines(
        attention::Status::Running,
        Some(InProgress::Run {
            since,
            executing: true,
        }),
    );
    assert_eq!(executing[0], "sweep · ▸ running", "{executing:?}");
    assert!(
        executing
            .iter()
            .any(|line| line.contains("running 30s of 1m timeout")),
        "{executing:?}"
    );
    assert!(
        executing.contains(&"  → stop it: rimz loop stop sweep".to_owned()),
        "{executing:?}"
    );
    let locked = lines(
        attention::Status::Running,
        Some(InProgress::Locked(InFlightRun {
            holder: Some(RunLockInfo {
                pid: 42,
                started_at: since,
            }),
            run: None,
        })),
    );
    assert_eq!(locked[0], "sweep · ▸ running", "{locked:?}");
    assert!(
        locked
            .iter()
            .any(|line| line.contains("running 30s of 1m timeout")),
        "{locked:?}"
    );
    let held = lines(
        attention::Status::Waiting,
        Some(InProgress::Run {
            since,
            executing: false,
        }),
    );
    assert_eq!(held[0], "sweep · ○ waiting", "{held:?}");
    assert!(
        !held
            .iter()
            .any(|line| line.contains("running 30s of 1m timeout")),
        "{held:?}"
    );
    assert!(
        !held.iter().any(|line| line.contains("loop stop")),
        "{held:?}"
    );
}

#[test]
fn record_exit_maps_terminal_spawn_results_only_with_run_id() {
    for (result, expected) in [
        (LoopRunResult::Completed, Some("0")),
        (LoopRunResult::Failed, Some("1")),
        (LoopRunResult::VerifyFailed, Some("123")),
        (LoopRunResult::TimedOut, Some("124")),
        (LoopRunResult::BudgetExceeded, Some("125")),
        (LoopRunResult::Canceled, Some("130")),
        (LoopRunResult::BudgetSkipped, None),
        (LoopRunResult::SurplusSkipped, None),
        (LoopRunResult::AccountSkipped, None),
        (LoopRunResult::Delivered, None),
        (LoopRunResult::TargetGone, None),
        (LoopRunResult::CheckSkipped, None),
        (LoopRunResult::SignalSkipped, None),
        (LoopRunResult::Expired, None),
        (LoopRunResult::Errored, None),
        (LoopRunResult::StartFailed, None),
        (LoopRunResult::Overlapped, None),
        (LoopRunResult::TakeoverBlocked, None),
    ] {
        let mut run = record(10, result);
        assert_eq!(record_exit(&run), None, "{result:?} without run_id");

        run.run_id = Some("run_0123456789abcdef01234567".to_owned());
        assert_eq!(record_exit(&run).as_deref(), expected, "{result:?}");
    }
}

#[test]
fn run_status_merges_failed_check_exit() {
    let mut failed = record(10, LoopRunResult::Failed);
    failed.run_id = Some("run_0123456789abcdef01234567".to_owned());
    failed.check = Some(CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: None,
        code: Some(127),
        timed_out: false,
        output: "missing".to_owned(),
    });

    let status = run_status(&failed);

    assert_eq!(status.glyph, "✗");
    assert_eq!(status.label, "failed (exit 127)");
    assert_eq!(record_exit(&failed).as_deref(), Some("127"));
}

#[test]
fn runs_table_shows_tokens_only_when_present() {
    let now = Timestamp::from_second(30).expect("timestamp");
    let without_tokens = record(10, LoopRunResult::Completed);
    let mut out = Vec::new();
    write_runs_table(&mut out, &[without_tokens], 10, now).unwrap();
    let out = anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string();
    assert!(!out.contains('↘'), "{out}");

    let mut with_tokens = record(20, LoopRunResult::Completed);
    with_tokens.input_tokens = Some(14_000);
    with_tokens.output_tokens = Some(269);
    let without_tokens = record(10, LoopRunResult::Failed);
    let mut out = Vec::new();
    write_runs_table(&mut out, &[without_tokens, with_tokens], 10, now).unwrap();
    let out = anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string();
    assert!(out.contains("↘ 14k ↗ 269"), "{out}");
    assert!(
        out.lines()
            .any(|line| line.contains("✗ failed") && line.ends_with('-')),
        "{out}"
    );
}

#[test]
fn sub_second_run_folds_keep_counts_without_a_note_column() {
    let first = scheduled(10, LoopRunResult::Completed);
    let mut latest = first.clone();
    latest.at += jiff::SignedDuration::from_millis(999);
    let table = runs_table(&[first.clone(), latest.clone()], 10);
    assert!(table.contains("✓ ok ×2"), "{table}");
    assert!(!table.contains("over"), "{table}");
    let ok_line = table
        .lines()
        .find(|line| line.contains("✓ ok ×2"))
        .expect(&table);
    assert_eq!(
        ok_line
            .split("  ")
            .map(str::trim)
            .filter(|cell| !cell.is_empty())
            .count(),
        3,
        "note column must be omitted when no row has a note:\n{table}"
    );

    let mut failed = scheduled(9, LoopRunResult::Failed);
    failed.error = Some("boom".into());
    let table = runs_table(&[failed, first, latest], 10);
    assert!(table.contains("boom"), "{table}");
    let ok_line = table
        .lines()
        .find(|line| line.contains("✓ ok ×2"))
        .expect(&table);
    assert_eq!(
        ok_line
            .split("  ")
            .map(str::trim)
            .filter(|cell| !cell.is_empty())
            .count(),
        4,
        "note column appears once a row carries a note:\n{table}"
    );
    assert!(ok_line.ends_with('-'), "{table}");
}

#[test]
fn collapsed_run_rows_ignore_reason_text_and_keep_the_newest_note() {
    let mut first = record(10, LoopRunResult::Failed);
    first.mode = Some(LoopRunMode::Scheduled);
    first.duration_ms = Some(10);
    first.check = Some(CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: None,
        code: Some(1),
        timed_out: false,
        output: "boom".to_owned(),
    });
    let mut second = first.clone();
    second.at = Timestamp::from_second(20).expect("timestamp");
    second.duration_ms = Some(20);
    let mut third = second.clone();
    third.at = Timestamp::from_second(30).expect("timestamp");
    third.check = Some(CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: None,
        code: Some(1),
        timed_out: false,
        output: "different".to_owned(),
    });
    let mut records = vec![first, second, third];

    let rows = collapsed_run_rows(&records);

    assert_eq!(
        rows.iter()
            .map(|row| (
                row.count,
                row.latest.at.as_second(),
                check_failure_line(row.latest),
            ))
            .collect::<Vec<_>>(),
        [(3, 30, Some("different".into()))]
    );

    for (record, millis) in records.iter_mut().zip([10_000, 10_400, 10_999]) {
        record.at = Timestamp::from_millisecond(millis).unwrap();
    }
    let table = runs_table(&records, 10);
    assert!(table.contains("✗ exit 1 ×3"), "{table}");
    assert!(!table.contains("over"), "{table}");
    assert!(
        table
            .lines()
            .any(|line| line.ends_with("10ms–20ms  different")),
        "{table}"
    );
}

fn coalesce_history(old_shape: bool) -> Vec<LoopRunRecord> {
    let completed = |second, duration_ms| {
        let mut row = scheduled(second, LoopRunResult::Completed);
        row.duration_ms = Some(duration_ms);
        row
    };
    let mut records = vec![completed(1, 834), completed(61, 906), completed(121, 1391)];
    records.extend((180..=540).step_by(60).map(|second| {
        if old_shape {
            old_deferred(second)
        } else {
            deferred(second)
        }
    }));
    records.push(completed(600, 450489));
    let mut follow_up = completed(601, 1583);
    follow_up.absorbed = 6;
    records.extend([follow_up, completed(660, 840), completed(720, 1720)]);
    records
}

#[test]
fn refused_fires_stay_with_the_holder_that_refused_them() {
    let gone = RunLockInfo {
        pid: 3003569,
        started_at: Timestamp::from_second(0).unwrap(),
    };
    let next = RunLockInfo {
        pid: 42424,
        started_at: Timestamp::from_second(70).unwrap(),
    };
    let mut records = (10..=60)
        .step_by(10)
        .map(|second| {
            let mut row = deferred(second);
            row.holder = Some(gone);
            row
        })
        .collect::<Vec<_>>();
    let mut waiting = deferred(80);
    waiting.holder = Some(next);
    records.push(waiting);
    records.push(
        serde_json::from_value(serde_json::json!({
            "task": "wait", "at": Timestamp::from_second(90).unwrap(),
            "result": "completed", "mode": "scheduled", "duration_ms": 47000,
            "run_lock": next,
        }))
        .unwrap(),
    );

    let table = runs_table(&records, 10);
    let lines = table.lines().collect::<Vec<_>>();
    assert_eq!(
        (
            lines.iter().position(|line| line.contains("✓ ok")
                && line.contains("47s")
                && line.ends_with("1 fire waited on it")),
            lines.iter().position(|line| line.contains("○ deferred ×6")),
            table.contains("HISTORY (newest first)"),
        ),
        (Some(2), Some(3), true),
        "{table}"
    );
}

fn run_lock_info(pid: u32, second: i64) -> RunLockInfo {
    RunLockInfo {
        pid,
        started_at: Timestamp::from_second(second).unwrap(),
    }
}

fn refused_by(mut record: LoopRunRecord, holder: RunLockInfo) -> LoopRunRecord {
    record.holder = Some(holder);
    record
}

fn with_run_lock(mut record: LoopRunRecord, holder: RunLockInfo) -> LoopRunRecord {
    record.run_lock = Some(holder);
    record
}

#[test]
fn an_uncontended_run_does_not_take_an_unrecorded_holders_fires() {
    let gone = run_lock_info(3003569, 0);
    let next = run_lock_info(42424, 70);
    let mut records = (10..=60)
        .step_by(10)
        .map(|second| refused_by(deferred(second), gone))
        .collect::<Vec<_>>();
    records.push(with_run_lock(scheduled(90, LoopRunResult::Completed), next));
    let table = runs_table(&records, 10);
    assert_eq!(
        collapsed_run_rows(&records)
            .iter()
            .map(|row| (row.latest.result, row.count, row.waited))
            .collect::<Vec<_>>(),
        [
            (LoopRunResult::Deferred, 6, 0),
            (LoopRunResult::Completed, 1, 0),
        ],
        "{table}"
    );
    assert!(!table.contains("waited on it"), "{table}");
    assert!(table.contains("HISTORY (newest first)"), "{table}");
}

#[test]
fn a_new_holder_separates_old_fires_even_when_its_record_has_no_stamp() {
    let gone = run_lock_info(3003569, 0);
    let next = run_lock_info(42424, 70);
    let mut records = (10..=60)
        .step_by(10)
        .map(|second| refused_by(deferred(second), gone))
        .collect::<Vec<_>>();
    records.extend([
        refused_by(deferred(80), next),
        scheduled(90, LoopRunResult::Completed),
    ]);
    let table = runs_table(&records, 10);
    assert_eq!(
        collapsed_run_rows(&records)
            .iter()
            .map(|row| (row.latest.result, row.count, row.waited))
            .collect::<Vec<_>>(),
        [
            (LoopRunResult::Deferred, 6, 0),
            (LoopRunResult::Completed, 1, 1),
        ],
        "{table}"
    );
    assert!(table.contains("HISTORY (newest first)"), "{table}");
}

#[test]
fn stamped_runs_take_holderless_fires_but_not_another_tenures_fires() {
    let gone = run_lock_info(42424, 0);
    let next = run_lock_info(42424, 25);
    let records = [
        old_deferred(10),
        refused_by(deferred(20), gone),
        with_run_lock(scheduled(30, LoopRunResult::Completed), next),
    ];
    let table = runs_table(&records, 10);
    assert_eq!(
        collapsed_run_rows(&records)
            .iter()
            .map(|row| (row.latest.result, row.count, row.waited))
            .collect::<Vec<_>>(),
        [
            (LoopRunResult::Deferred, 1, 0),
            (LoopRunResult::Completed, 1, 1),
        ],
        "{table}"
    );
    assert!(table.contains("HISTORY (newest first)"), "{table}");
}

#[test]
fn stopped_holders_take_their_fires_without_a_checkout_on_the_record() {
    let stopped = run_lock_info(11, 0);
    let next = run_lock_info(22, 30);
    let mut records = [
        refused_by(deferred(10), stopped),
        refused_by(overlap(11), stopped),
        with_run_lock(scheduled(20, LoopRunResult::Canceled), stopped),
        with_run_lock(scheduled(40, LoopRunResult::Completed), next),
    ];
    for index in [0, 1, 3] {
        records[index].checkout = Some("/repo/alpha".into());
    }
    let table = runs_table(&records, 10);
    assert_eq!(
        collapsed_run_rows(&records)
            .iter()
            .map(|row| (row.latest.result, row.skipped, row.waited))
            .collect::<Vec<_>>(),
        [
            (LoopRunResult::Canceled, 1, 1),
            (LoopRunResult::Completed, 0, 0),
        ],
        "{table}"
    );
    assert!(table.contains("HISTORY (newest first)"), "{table}");
}

#[test]
fn recorded_gate_refusals_keep_their_fire_count_on_the_row() {
    let holder = run_lock_info(11, 0);
    for result in [
        LoopRunResult::ThrottleSkipped,
        LoopRunResult::CapacityHeld,
        LoopRunResult::BudgetSkipped,
        LoopRunResult::AccountSkipped,
        LoopRunResult::SurplusSkipped,
    ] {
        let records = [
            refused_by(overlap(10), holder),
            refused_by(deferred(11), holder),
            with_run_lock(scheduled(20, result), holder),
        ];
        let table = runs_table(&records, 10);
        let rows = collapsed_run_rows(&records);
        assert_eq!((rows[0].skipped, rows[0].waited), (1, 1), "{table}");
        assert!(table.contains("HISTORY (newest first)"), "{table}");
    }
}

#[test]
fn late_skip_policy_refusals_fold_back_into_their_recorded_holder() {
    let holder = run_lock_info(11, 0);
    let records = [
        with_run_lock(scheduled(10, LoopRunResult::Completed), holder),
        refused_by(overlap(20), holder),
    ];
    let table = runs_table(&records, 10);
    let rows = collapsed_run_rows(&records);
    assert_eq!((rows.len(), rows[0].skipped), (1, 1), "{table}");
    assert!(table.contains("HISTORY (newest first)"), "{table}");
}

#[test]
fn late_refusals_of_an_earlier_run_fold_only_into_their_holder() {
    let first = run_lock_info(11, 0);
    let newest = run_lock_info(22, 25);
    let records = [
        with_run_lock(scheduled(10, LoopRunResult::Completed), first),
        refused_by(overlap(20), first),
        with_run_lock(scheduled(30, LoopRunResult::Completed), newest),
    ];
    let rows = collapsed_run_rows(&records);
    assert_eq!((rows[0].skipped, rows[1].skipped), (1, 0));
}

#[test]
fn lock_holding_at_lock_records_keep_their_own_row_and_matched_fires() {
    let holder = run_lock_info(11, 0);
    let detail = "resident launch completed during room birth — skipped";
    for (result, label, skipped, waited) in [
        (LoopRunResult::Overlapped, "overlapped", 1, 0),
        (LoopRunResult::Deferred, "deferred", 0, 1),
    ] {
        let mut held = with_run_lock(scheduled(20, result), holder);
        held.error = Some(detail.into());
        held.duration_ms = Some(2000);
        let records = [
            refused_by(deferred(10), holder),
            held.clone(),
            scheduled(30, LoopRunResult::Completed),
        ];
        let table = runs_table(&records, 10);
        let lines = table.lines().collect::<Vec<_>>();
        assert_eq!(
            (
                lines
                    .iter()
                    .position(|line| line.contains("✓ ok") && !line.contains("fire")),
                lines.iter().position(|line| line.contains(label)
                    && line.contains("2.0s")
                    && line.ends_with(&format!("{detail} · 1 fire waited on it"))),
                table.contains("HISTORY (newest first)"),
            ),
            (Some(2), Some(3), true),
            "{table}"
        );
        let rows = collapsed_run_rows(&records);
        assert_eq!(
            rows.iter()
                .map(|row| (
                    row.latest.at.as_second(),
                    row.count,
                    row.skipped,
                    row.waited
                ))
                .collect::<Vec<_>>(),
            [(20, 1, 0, 1), (30, 1, 0, 0)]
        );

        let records = [held, scheduled(30, LoopRunResult::Completed)];
        let table = runs_table(&records, 10);
        let rows = collapsed_run_rows(&records);
        assert_eq!(
            (
                rows.len(),
                rows[0].latest.result,
                rows[0].skipped,
                rows[0].waited
            ),
            (1, LoopRunResult::Completed, skipped, waited),
            "{table}"
        );
        assert!(table.contains("HISTORY (newest first)"), "{table}");
    }
}

#[test]
fn late_refusals_of_unrecorded_holders_keep_the_already_observed_new_tenure() {
    let gone = run_lock_info(11, 0);
    let next = run_lock_info(22, 15);
    let records = [
        with_run_lock(scheduled(20, LoopRunResult::Completed), next),
        refused_by(overlap(30), gone),
        scheduled(40, LoopRunResult::Completed),
    ];
    let table = runs_table(&records, 10);
    assert_eq!(
        collapsed_run_rows(&records)
            .iter()
            .map(|row| (row.latest.result, row.count, row.skipped))
            .collect::<Vec<_>>(),
        [
            (LoopRunResult::Completed, 1, 0),
            (LoopRunResult::Overlapped, 1, 0),
            (LoopRunResult::Completed, 1, 0),
        ],
        "{table}"
    );
}

#[test]
fn legacy_run_boundaries_preserve_single_holder_gaps_even_for_late_refusals() {
    let first = run_lock_info(11, 0);
    let second = run_lock_info(22, 25);
    let records = [
        refused_by(overlap(10), first),
        scheduled(20, LoopRunResult::Completed),
        refused_by(overlap(30), second),
        scheduled(40, LoopRunResult::Completed),
        refused_by(overlap(50), first),
        scheduled(60, LoopRunResult::Completed),
    ];
    let table = runs_table(&records, 10);
    assert_eq!(
        collapsed_run_rows(&records)
            .iter()
            .map(|row| (row.count, row.skipped))
            .collect::<Vec<_>>(),
        [(3, 3)],
        "{table}"
    );
    assert!(table.contains("HISTORY (newest first)"), "{table}");
}

#[test]
fn spent_fires_keep_their_own_folded_rows_without_inflating_later_run_counts() {
    let first = run_lock_info(11, 0);
    let second = run_lock_info(22, 30);
    let third = run_lock_info(33, 50);
    let mut completed = with_run_lock(scheduled(90, LoopRunResult::Completed), third);
    completed.cost_usd = Some(1.0);
    completed.input_tokens = Some(10);
    let mut records = vec![
        refused_by(deferred(10), first),
        refused_by(deferred(20), first),
        refused_by(deferred(40), second),
        completed,
    ];
    for record in &mut records {
        record.checkout = Some("/repo/alpha".into());
    }
    let table = runs_table(&records, 10);
    assert_eq!(
        collapsed_run_rows(&records)
            .iter()
            .map(|row| (
                row.latest.result,
                row.latest.at.as_second(),
                row.count,
                row.waited
            ))
            .collect::<Vec<_>>(),
        [
            (LoopRunResult::Deferred, 20, 2, 0),
            (LoopRunResult::Deferred, 40, 1, 0),
            (LoopRunResult::Completed, 90, 1, 0),
        ],
        "{table}"
    );
    assert!(!table.contains("waited on it"), "{table}");
    assert!(runs_table(&records, 1).contains("HISTORY (newest first · 1 of 3 rows)\n"));

    let mut manual = record(95, LoopRunResult::Completed);
    manual.mode = Some(LoopRunMode::Manual);
    records.push(manual);
    let table = runs_table(&records, 10);
    assert!(table.contains("manual"), "{table}");
    assert_eq!(collapsed_run_rows(&records).len(), 4, "{table}");
}

#[test]
fn holderless_fires_join_only_the_run_their_blocking_run_names() {
    let named = rimz::ids::WorkflowRunId::new();
    let blocked_by = |mut record: LoopRunRecord, run: &rimz::ids::WorkflowRunId| {
        record.holder = None;
        record.blocking_run = Some(run.clone());
        record
    };
    let mut named_row = scheduled(25, LoopRunResult::Completed);
    named_row.run_id = Some(named.to_string());
    let mut error = scheduled(50, LoopRunResult::Errored);
    error.error = Some("the fire ended before it published a run".into());
    let mut records = vec![
        blocked_by(overlap(20), &rimz::ids::WorkflowRunId::new()),
        blocked_by(deferred(21), &named),
        named_row,
        blocked_by(overlap(30), &rimz::ids::WorkflowRunId::new()),
        blocked_by(deferred(40), &rimz::ids::WorkflowRunId::new()),
        error,
    ];
    for record in &mut records {
        record.checkout = Some("/repo".into());
    }
    let table = runs_table(&records, 10);
    assert_eq!(
        collapsed_run_rows(&records)
            .iter()
            .map(|row| (row.latest.result, row.skipped, row.waited))
            .collect::<Vec<_>>(),
        [
            (LoopRunResult::Overlapped, 0, 0),
            (LoopRunResult::Completed, 0, 1),
            (LoopRunResult::Overlapped, 0, 0),
            (LoopRunResult::Deferred, 0, 0),
            (LoopRunResult::Errored, 0, 0),
        ],
        "{table}"
    );
    assert!(
        table.matches("waited on it").count() == 1 && !table.contains("run already active"),
        "{table}"
    );
    let logs = logs_text(&records, 10, false);
    assert_eq!(
        (
            logs.matches(" overlapped · ").count(),
            logs.matches(" deferred · ").count(),
            logs.matches("waited on it").count(),
            logs.contains("run already active"),
        ),
        (2, 1, 1, false),
        "{logs}"
    );
}

#[test]
fn coalesce_history_separates_the_busy_run_and_folds_the_follow_up() {
    let records = coalesce_history(false);
    let table = runs_table(&records, 10);
    assert_eq!(
        (
            collapsed_run_rows(&records)
                .iter()
                .map(|row| row.count)
                .collect::<Vec<_>>(),
            table.contains("deferred"),
            table
                .lines()
                .any(|line| line.contains("7m") && line.ends_with("7 fires waited on it")),
            table.matches("✓ ok ×3").count(),
            table.contains("840ms–1.7s  over 1m"),
            table.contains("HISTORY (newest first)"),
        ),
        (vec![3, 1, 3], false, true, 2, true, true),
        "{table}"
    );
}

#[test]
fn old_deferred_prose_folds_like_typed_holder_records() {
    assert_eq!(
        runs_table(&coalesce_history(true), 10),
        runs_table(&coalesce_history(false), 10)
    );
}

#[test]
fn at_lock_fires_wait_for_a_run_in_their_own_checkout_past_other_gates() {
    let in_checkout = |mut row: LoopRunRecord, checkout: &str| {
        row.checkout = Some(PathBuf::from(checkout));
        row
    };
    let records = [
        in_checkout(deferred(10), "/repo/alpha"),
        in_checkout(overlap(11), "/repo/alpha"),
        in_checkout(scheduled(20, LoopRunResult::Completed), "/repo/beta"),
        in_checkout(scheduled(30, LoopRunResult::BudgetSkipped), "/repo/alpha"),
        in_checkout(scheduled(40, LoopRunResult::Completed), "/repo/alpha"),
    ];
    let table = runs_table(&records, 10);
    let notes = table
        .lines()
        .filter(|line| line.contains("✓ ok"))
        .collect::<Vec<_>>();
    assert_eq!(
        (
            collapsed_run_rows(&records).len(),
            notes.iter().any(|line| line
                .ends_with("alpha · 1 fire waited on it · 1 fire skipped, run already active")),
            notes.iter().any(|line| line.ends_with("beta")),
            table.contains("HISTORY (newest first)"),
        ),
        (3, true, true, true),
        "{table}"
    );
}

#[test]
fn typed_run_keys_fold_watch_times_and_gate_reasons_but_keep_identities_and_verdicts() {
    use rimz::harness::signal::WatchVerdict;
    let mut watch = scheduled(10, LoopRunResult::Completed);
    watch.watch = Some(WatchVerdict::Exited {
        code: Some(0),
        elapsed_ms: 1000,
    });
    let mut later_watch = watch.clone();
    later_watch.at = Timestamp::from_second(20).unwrap();
    later_watch.watch = Some(WatchVerdict::Exited {
        code: Some(0),
        elapsed_ms: 2000,
    });
    let mut budget = scheduled(10, LoopRunResult::BudgetSkipped);
    budget.error = Some("daily cap reached".into());
    let mut later_budget = budget.clone();
    later_budget.at = Timestamp::from_second(20).unwrap();
    later_budget.error = Some("room budget reached".into());
    let mut run = scheduled(10, LoopRunResult::Completed);
    run.run_id = Some("run_first".into());
    let mut later_run = run.clone();
    later_run.run_id = Some("run_second".into());
    let mut judge = scheduled(10, LoopRunResult::CheckSkipped);
    judge.judge = vec![
        serde_json::from_value(serde_json::json!({
            "profile": "review", "kind": "claude", "verdict": true
        }))
        .unwrap(),
    ];
    let mut declined = judge.clone();
    declined.judge[0].verdict = Some(false);
    let collided = vec![
        overlap(10),
        scheduled(20, LoopRunResult::Completed),
        overlap(30),
        overlap(40),
        scheduled(50, LoopRunResult::Completed),
    ];
    let cases = [
        vec![watch, later_watch],
        vec![budget, later_budget],
        vec![run, later_run],
        vec![judge, declined],
        collided,
    ];
    let actual = cases
        .iter()
        .map(|records| {
            collapsed_run_rows(records)
                .iter()
                .map(|row| (row.count, row.skipped))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        [
            vec![(2, 0)],
            vec![(2, 0)],
            vec![(1, 0), (1, 0)],
            vec![(1, 0), (1, 0)],
            vec![(2, 3)]
        ]
    );
    let table = runs_table(&cases[1], 10);
    assert!(
        table
            .lines()
            .any(|line| line.contains("over 10s") && line.contains("room budget reached")),
        "{table}"
    );
}

#[test]
fn collapsed_judge_skips_sum_spend_and_tokens_and_range_durations() {
    let records = [
        (10, 1000, Some(0.1), Some(1000), Some(100)),
        (20, 2000, Some(0.2), Some(2000), Some(200)),
        (30, 1500, None, None, None),
    ]
    .map(|(second, duration, cost, input, output)| {
        let mut row = scheduled(second, LoopRunResult::CheckSkipped);
        row.judge = vec![
            serde_json::from_value(serde_json::json!({
                "profile": "review", "kind": "claude", "verdict": false, "reason": "not yet"
            }))
            .unwrap(),
        ];
        row.duration_ms = Some(duration);
        row.cost_usd = cost;
        row.input_tokens = input;
        row.output_tokens = output;
        row
    });
    let table = runs_table(&records, 10);
    assert_eq!(
        (
            table.contains("judge declined ×3"),
            table.contains("$0.30"),
            table.contains("↘ 3k ↗ 300"),
            table.contains("1.0s–2.0s"),
            table.contains("over 20s · not yet")
        ),
        (true, true, true, true, true),
        "{table}"
    );
}

#[test]
fn logs_keep_full_check_output_for_failed_and_gated_records() {
    let seven = "l1\nl2\nl3\nl4\nl5\nl6\nl7\n";
    let mut failed = scheduled(80, LoopRunResult::Failed);
    failed.check = Some(check(Some(1), seven));
    let mut gated = scheduled(80, LoopRunResult::CheckSkipped);
    gated.check = Some(check(Some(1), seven));
    for record in [failed, gated] {
        let out = logs_text(std::slice::from_ref(&record), 10, false);
        assert!(out.contains("  │ l1\n  │ l2\n  │ l3\n"), "{out}");
        assert!(!out.contains("full output"), "{out}");
    }
}

#[test]
fn overlaps_fold_into_the_run_that_follows_them() {
    let mut records = (1..=4).map(overlap).collect::<Vec<_>>();
    let mut failed = scheduled(5, LoopRunResult::Failed);
    failed.error = Some("checkout changed".to_owned());
    records.push(failed);

    let rows = collapsed_run_rows(&records);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].count, rows[0].skipped), (1, 4));
    let table = runs_table(&records, 10);
    assert!(!table.contains("overlapped"), "{table}");
    assert!(
        table.contains("checkout changed · 4 fires skipped, run already active"),
        "{table}"
    );
    assert!(table.contains("HISTORY (newest first)"), "{table}");

    let records = vec![
        scheduled(10, LoopRunResult::Completed),
        overlap(20),
        scheduled(30, LoopRunResult::Completed),
    ];
    let rows = collapsed_run_rows(&records);
    let table = runs_table(&records, 10);
    assert_eq!(
        (
            rows.iter()
                .map(|row| (row.count, row.skipped))
                .collect::<Vec<_>>(),
            table.matches("✓ ok").count(),
            table.contains("✓ ok ×2"),
        ),
        (vec![(1, 0), (1, 1)], 2, false),
        "{table}"
    );
    assert!(
        table.contains("1 fire skipped, run already active"),
        "{table}"
    );
}

#[test]
fn trailing_at_lock_fires_keep_their_folded_rows_in_show() {
    let records = vec![
        scheduled(10, LoopRunResult::Completed),
        overlap(20),
        overlap(30),
    ];
    let table = runs_table(&records, 10);
    assert!(table.contains("○ overlapped ×2"), "{table}");
    assert_eq!(table.matches("✓ ok").count(), 1, "{table}");
    let only_trailing = runs_table(&[overlap(10), deferred(20)], 10);
    assert!(
        only_trailing.contains("○ overlapped") && only_trailing.contains("○ deferred"),
        "{only_trailing}"
    );
}

#[test]
fn runs_table_is_newest_first_and_limits_from_the_newest() {
    let records = vec![
        scheduled(10, LoopRunResult::Failed),
        scheduled(20, LoopRunResult::Completed),
    ];
    let table = runs_table(&records, 10);
    assert!(
        table.find("✓ ok").unwrap() < table.find("✗ failed").unwrap(),
        "{table}"
    );

    let table = runs_table(&records, 1);
    assert!(table.contains("✓ ok"), "{table}");
    assert!(!table.contains("✗ failed"), "{table}");
    assert!(
        table.contains("HISTORY (newest first · 1 of 2 rows)"),
        "{table}"
    );
}

#[test]
fn runs_table_drops_uniform_mode_and_empty_cost() {
    let mut records = vec![
        scheduled(10, LoopRunResult::Failed),
        scheduled(20, LoopRunResult::Completed),
    ];
    let table = runs_table(&records, 10);
    assert!(
        !table.contains("scheduled") && !table.contains('$'),
        "{table}"
    );

    let mut manual = record(30, LoopRunResult::Failed);
    manual.mode = Some(LoopRunMode::Manual);
    manual.cost_usd = Some(0.25);
    records.push(manual);
    let table = runs_table(&records, 10);
    assert!(table.contains("manual"), "{table}");
    assert!(table.contains("scheduled"), "{table}");
    assert!(table.contains("$0.25"), "{table}");
}

#[test]
fn loop_logs_forensics_print_a_signal_payload_under_its_name() {
    use super::super::run_report::{Forensics, write_record_forensics};
    use rimz::harness::schedule::run_log::SignalRecord;

    let render = |payload: serde_json::Map<String, serde_json::Value>| {
        let mut detail = record(20, LoopRunResult::Delivered);
        detail.signal = Some(SignalRecord {
            name: "deploy.finished".parse().expect("signal name"),
            payload,
        });
        let mut out = Vec::new();
        write_record_forensics(
            &mut out,
            None,
            &detail,
            None,
            ui::prose::Prose::Raw,
            Forensics::Full,
        )
        .unwrap();
        anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string()
    };

    let payload = serde_json::json!({"detail": {"a": 1}, "env": "prod"});
    let out = render(payload.as_object().expect("object").clone());
    assert!(
        out.contains("  signal: deploy.finished\n  {\"detail\":{\"a\":1},\"env\":\"prod\"}\n"),
        "{out}"
    );

    let out = render(serde_json::Map::new());
    assert!(out.ends_with("  signal: deploy.finished\n"), "{out}");
}

#[test]
fn watch_history_uses_verdict_words_and_output_path() {
    use rimz::harness::signal::WatchVerdict;

    for (verdict, expected) in [
        (
            WatchVerdict::Exited {
                code: Some(0),
                elapsed_ms: 3_000,
            },
            "exit 0 after 3s",
        ),
        (
            WatchVerdict::Exited {
                code: Some(3),
                elapsed_ms: 3_000,
            },
            "exit 3 after 3s",
        ),
        (
            WatchVerdict::Exited {
                code: None,
                elapsed_ms: 3_000,
            },
            "killed by signal after 3s",
        ),
        (
            WatchVerdict::TimedOut { elapsed_ms: 3_000 },
            "timed out after 3s",
        ),
        (
            WatchVerdict::Lost {
                detail: "watcher process exited without reporting".to_owned(),
                elapsed_ms: 3_000,
            },
            "watcher died after 3s; the command may still be running or may have died with it",
        ),
    ] {
        for result in [
            LoopRunResult::Delivered,
            LoopRunResult::Failed,
            LoopRunResult::TimedOut,
            LoopRunResult::CheckSkipped,
        ] {
            let mut detail = record(20, result);
            detail.watch = Some(verdict.clone());
            detail.duration_ms = Some(0);
            detail.check = Some(CheckRecord {
                duration_ms: None,
                agent: None,
                code: match verdict {
                    WatchVerdict::Exited { code, .. } => code,
                    _ => None,
                },
                timed_out: matches!(verdict, WatchVerdict::TimedOut { .. }),
                output: "last line".to_owned(),
                output_path: Some("/tmp/wait.log".into()),
            });
            assert_eq!(record_exit(&detail).as_deref(), Some(expected));
            let logs = logs_text(std::slice::from_ref(&detail), 5, false);
            assert_eq!(logs.matches(expected).count(), 1, "{logs}");
            assert!(
                logs.contains("  output: /tmp/wait.log\n  │ last line"),
                "{logs}"
            );
            assert!(!logs.contains("after 3s in"), "{logs}");
            let mut table = Vec::new();
            write_runs_table(
                &mut table,
                &[detail],
                5,
                Timestamp::from_second(30).unwrap(),
            )
            .unwrap();
            let table = String::from_utf8(table).unwrap();
            assert!(table.contains("3.0s"), "{table}");
            assert!(!table.contains("0ms"), "{table}");
        }
    }
}

#[test]
fn a_running_task_shows_its_held_starts_beside_it() {
    let now = Timestamp::from_second(100_000).unwrap();
    let running = RunLockInfo {
        pid: 41,
        started_at: now - jiff::SignedDuration::from_secs(120),
    };
    let since = Some(running.started_at);
    assert_eq!(in_flight_text(since, 2, now), "▸ running 2m · ○ 2 held");
    assert_eq!(in_flight_text(since, 0, now), "▸ running 2m");
    assert_eq!(in_flight_text(None, 2, now), "▸ running · ○ 2 held");
    let in_flight = InFlightRun {
        holder: Some(running),
        run: None,
    };
    assert_eq!(running_text_full(&in_flight, now), "▸ running 2m · pid 41");
}

#[test]
fn a_sub_cent_run_cost_is_not_shown_as_free() {
    assert_eq!(run_cost(0.0), "$0.00");
    assert_eq!(run_cost(0.0031), "<$0.01");
    assert_eq!(run_cost(0.006), "$0.01");
    assert_eq!(run_cost(1.239), "$1.24");
}

#[test]
fn throttle_skipped_notes_use_the_warning_tone() {
    let mut skipped = record(10, LoopRunResult::ThrottleSkipped);
    skipped.error = Some("gave up waiting for capacity".into());
    let mut out = Vec::new();
    write_runs_table(
        &mut out,
        &[skipped],
        10,
        Timestamp::from_second(30).unwrap(),
    )
    .unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.contains(&ui::paint(
            ui::palette::warn(),
            "gave up waiting for capacity"
        )),
        "{out:?}"
    );
}

/// The id of the `sweep` task the run fixtures fire, the same for every fixture in the process.
fn sweep_id() -> &'static rimz::ids::TaskId {
    static ID: std::sync::OnceLock<rimz::ids::TaskId> = std::sync::OnceLock::new();
    ID.get_or_init(rimz::ids::TaskId::new)
}

fn sweep_record() -> rimz::harness::schedule::task_record::TaskRecord {
    use rimz::harness::schedule::task_record::{Binding, Scope, TaskRecord};
    TaskRecord {
        binding: Binding {
            scope: Scope::Machine,
            name: "sweep".into(),
        },
        retired_at: None,
        arming: None,
        strikes: 0,
        counted: Vec::new(),
        scheduled: BTreeMap::new(),
        quiet: None,
        marks: BTreeMap::new(),
        condition_latches: BTreeMap::new(),
    }
}

fn task_run(state: &str, lane: &str, step: &str, second: i64) -> rimz::store::workflow_run::Record {
    run_record(
        &rimz::ids::WorkflowRunId::new(),
        &rimz::ids::FireId::new(sweep_id()),
        &PathBuf::from(format!("/repo/{lane}")),
        state,
        step,
        second,
    )
}

fn task_rows(records: &[rimz::store::workflow_run::Record]) -> Vec<list::WorkflowRunRow> {
    let mut rows = list::WorkflowRunRow::for_show(
        records,
        Some((sweep_id(), &sweep_record())),
        &rimz::store::workflow_run::StepAgents::new(&[], &[]),
        Timestamp::from_second(100).unwrap(),
    );
    for row in &mut rows {
        let id = row.id.to_string();
        row.named(format!("rimz workflow show {id}"));
    }
    rows
}

#[test]
fn workflow_run_projection_lists_finished_runs_without_a_ledger_entry() {
    let live = task_run("running", "a", "gate", 10);
    let done = task_run("done", "b", "merge", 30);
    let failed = task_run("failed", "c", "gate", 40);
    let other = run_record(
        &rimz::ids::WorkflowRunId::new(),
        &rimz::ids::FireId::new(&rimz::ids::TaskId::new()),
        Path::new("/repo/d"),
        "done",
        "gate",
        50,
    );
    let rows = task_rows(&[done.clone(), live.clone(), failed.clone(), other]);
    let json = serde_json::to_value(&rows).unwrap();
    let ids = json
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [&live.id, &failed.id, &done.id].map(|id| serde_json::json!(id)),
        "{json}"
    );
    assert!(json[0].get("terminal_at").is_none(), "{json}");
    for (row, state, at) in [(&json[1], "failed", 70), (&json[2], "done", 60)] {
        assert_eq!(row["state"], state, "{json}");
        assert!(
            row.get("step").is_none(),
            "an ended run has no open step: {json}"
        );
        assert_eq!(
            row["terminal_at"],
            serde_json::json!(Timestamp::from_second(at).unwrap()),
            "{json}"
        );
    }
}

fn runs_section(view: &ShowView, runs: usize) -> String {
    let mut out = Vec::new();
    render_show(&mut out, view, runs).unwrap();
    let text = anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string();
    text.split("\nHISTORY")
        .nth(1)
        .map(|section| format!("HISTORY{section}"))
        .unwrap_or_else(|| panic!("no HISTORY section: {text}"))
}

#[test]
fn workflow_runs_keep_distinct_ids_and_cap_by_runs() {
    let mut view = workflow_view();
    view.worktrees.clear();
    view.entry.each_worktree = false;
    let live = task_run("running", "x", "gate", 5);
    let records = [
        live.clone(),
        task_run("done", "a", "merge", 70),
        task_run("done", "a", "merge", 60),
        task_run("done", "a", "merge", 50),
        task_run("failed", "a", "merge", 45),
        task_run("done", "a", "merge", 40),
    ];
    view.workflow_runs = task_rows(&records);
    let text = runs_section(&view, 10);
    let lines = text.lines().collect::<Vec<_>>();
    assert_eq!(lines[0], "HISTORY (newest first)", "{text}");
    assert_eq!(
        lines.iter().filter(|line| line.contains("✓ done")).count(),
        4,
        "distinct workflow run ids keep distinct rows:\n{text}"
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("✗ failed"))
            .count(),
        1,
        "{text}"
    );
    assert!(
        text.contains(&format!("→ rimz workflow show {}", live.id)),
        "{text}"
    );
    let capped = runs_section(&view, 2);
    assert!(
        capped.starts_with("HISTORY (newest first · 2 of 6 rows)\n"),
        "{capped}"
    );
    assert!(capped.contains(&short_run_id(&live.id)), "{capped}");
    assert!(capped.contains(&short_run_id(&records[1].id)), "{capped}");
    assert!(!capped.contains("✗ failed"), "{capped}");
}

fn workflow_logs(records: &[LoopRunRecord], runs: &[list::WorkflowRunRow], failed: bool) -> String {
    let mut out = Vec::new();
    write_log_records(
        &mut out,
        None,
        records,
        &refused_fire_attribution(records),
        None,
        Some(runs),
        None,
        10,
        failed,
    )
    .unwrap();
    anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string()
}

#[test]
fn workflow_log_blocks_show_their_runs_state_and_command() {
    let failed = task_run("failed", "a", "gate", 40);
    let done = task_run("done", "b", "merge", 50);
    let holder = task_run("running", "c", "gate", 20);
    let gone = rimz::ids::WorkflowRunId::new();
    let runs = task_rows(&[failed.clone(), done.clone(), holder.clone()]);
    let naming = |mut record: LoopRunRecord, id: &rimz::ids::WorkflowRunId| {
        record.run_id = Some(id.to_string());
        record
    };
    let records = [
        naming(scheduled(10, LoopRunResult::Launched), &failed.id),
        naming(scheduled(20, LoopRunResult::Launched), &done.id),
        naming(scheduled(30, LoopRunResult::Launched), &gone),
        naming(scheduled(60, LoopRunResult::WorkflowSkipped), &holder.id),
    ];
    let text = workflow_logs(&records, &runs, false);
    for (id, state) in [
        (&failed.id, "failed · gate failed"),
        (&done.id, "done"),
        (&holder.id, "running at step 1"),
    ] {
        assert!(text.contains(&format!("  run: {id} · {state}")), "{text}");
        assert!(
            text.contains(&format!("  → rimz workflow show {id}\n")),
            "{text}"
        );
    }
    assert!(text.contains(&format!("  run: {gone} · gone\n")), "{text}");
    assert!(!text.contains(&format!("workflow show {gone}")), "{text}");
    let failures = workflow_logs(&records, &runs, true);
    assert!(
        failures.contains(&format!("run: {} · failed", failed.id)),
        "{failures}"
    );
    assert!(!failures.contains(done.id.as_str()), "{failures}");
}

#[test]
fn workflow_log_overlap_names_its_blocking_run() {
    let holder = task_run("running", "c", "gate", 20);
    let runs = task_rows(std::slice::from_ref(&holder));
    for result in [LoopRunResult::Overlapped, LoopRunResult::Deferred] {
        let mut record = scheduled(30, result);
        record.blocking_run = Some(holder.id.clone());
        let text = workflow_logs(std::slice::from_ref(&record), &runs, false);
        assert!(
            text.contains(&format!("  blocked by: {} · running at step 1", holder.id)),
            "{text}"
        );
        assert_eq!(
            text.matches(&format!("rimz workflow show {}", holder.id))
                .count(),
            1,
            "{text}"
        );
    }
}

fn quiet_fires(count: u64, streak: u64, second: i64) -> run_log::QuietFires {
    let mut last = scheduled(second, LoopRunResult::Completed);
    last.duration_ms = Some(1_200);
    last.checkout = Some("/repo".into());
    last.run_id = Some("wf_quiet".into());
    last.check = Some(check(Some(0), "nothing to do"));
    run_log::QuietFires {
        count,
        streak,
        last,
    }
}

fn quiet_logs_text(
    records: &[LoopRunRecord],
    quiet: &run_log::QuietFires,
    limit: usize,
    failed: bool,
) -> String {
    let mut out = Vec::new();
    write_log_records(
        &mut out,
        None,
        records,
        &refused_fire_attribution(records),
        None,
        None,
        Some(quiet),
        limit,
        failed,
    )
    .unwrap();
    anstream::adapter::strip_str(&String::from_utf8(out).unwrap()).to_string()
}

#[test]
fn show_reads_quiet_fires_beside_the_rows_they_left_out() {
    let mut view = show_view(false);
    view.records.clear();
    let empty = show_text(&view);
    view.quiet = Some(quiet_fires(3, 3, 90));
    let quiet_only = show_text(&view);
    assert_ne!(quiet_only, empty);
    assert!(quiet_only.starts_with("sweep · ✓ ok\n"), "{quiet_only}");
    assert!(
        quiet_only.contains("last output: nothing to do"),
        "{quiet_only}"
    );
    assert!(
        quiet_only.contains("quiet successes: 3, newest 10s ago"),
        "{quiet_only}"
    );
    assert!(!quiet_only.contains("LAST RUN"), "{quiet_only}");
    assert!(!quiet_only.contains("LAST QUIET FIRE"), "{quiet_only}");
    assert!(
        !quiet_only.contains("no row of its own kept"),
        "{quiet_only}"
    );

    let mut failed = scheduled(95, LoopRunResult::Failed);
    failed.error = Some("check exited 1".into());
    view.records = vec![failed.clone()];
    view.status = attention::Status::Failing("check exited 1".into());
    let quiet_then_failure = show_text(&view);
    assert!(
        quiet_then_failure.starts_with("sweep · ✗ failing\n"),
        "{quiet_then_failure}"
    );
    assert!(
        quiet_then_failure.contains("quiet successes: 3, newest 10s ago"),
        "{quiet_then_failure}"
    );
    assert!(
        !quiet_then_failure.contains("LAST QUIET FIRE"),
        "{quiet_then_failure}"
    );

    failed.at = Timestamp::from_second(50).unwrap();
    view.records = vec![failed];
    view.status = attention::Status::Ok;
    view.quiet = Some(quiet_fires(4, 1, 90));
    let failure_then_quiet = show_text(&view);
    assert!(
        failure_then_quiet.starts_with("sweep · ✓ ok\n"),
        "{failure_then_quiet}"
    );
    assert!(
        failure_then_quiet.contains("quiet successes: 1 since the failure 50s ago, newest 10s ago"),
        "{failure_then_quiet}"
    );

    let mut other = quiet_fires(4, 1, 90);
    other.last.check = Some(check(Some(0), "something else"));
    view.quiet = Some(other);
    let other_quiet = show_text(&view);
    assert_ne!(other_quiet, failure_then_quiet);
    assert!(
        other_quiet.contains("last output: something else"),
        "{other_quiet}"
    );

    let mut launched = scheduled(100, LoopRunResult::Launched);
    launched.run_id = Some("wf_live".into());
    view.records = vec![launched];
    view.quiet = Some(quiet_fires(3, 3, 90));
    let in_flight = show_text(&view);
    assert!(
        in_flight.contains("quiet successes: 3, newest 10s ago")
            && in_flight.contains("last output: nothing to do"),
        "{in_flight}"
    );
    assert!(in_flight.contains("0s ago  ✓ launched"), "{in_flight}");
}

#[test]
fn logs_give_quiet_fires_one_block_in_time_order() {
    let quiet = quiet_fires(5, 2, 90);
    let only = quiet_logs_text(&[], &quiet, 10, false);
    assert!(only.contains("5 quiet fires · 2 in a row"), "{only}");
    assert_eq!(only.matches("nothing to do").count(), 1, "{only}");
    assert!(
        only.contains("command exited 0 · no row of its own kept"),
        "{only}"
    );

    let mut older = scheduled(40, LoopRunResult::Failed);
    older.error = Some("older failure".into());
    let mut newer = scheduled(95, LoopRunResult::Failed);
    newer.error = Some("newer failure".into());
    let text = quiet_logs_text(&[older.clone(), newer.clone()], &quiet, 10, false);
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {text}"))
    };
    assert!(at("older failure") < at("quiet fires") && at("quiet fires") < at("newer failure"));

    let text = quiet_logs_text(&[older.clone()], &quiet, 10, false);
    assert!(
        text.find("older failure") < text.find("quiet fires"),
        "{text}"
    );

    // `-n` takes the newest blocks, the quiet block among them at its last fire's time.
    let limited = quiet_logs_text(&[older.clone(), newer.clone()], &quiet, 1, false);
    assert!(limited.contains("newer failure"), "{limited}");
    assert!(!limited.contains("quiet fires"), "{limited}");
    let limited = quiet_logs_text(&[older.clone()], &quiet, 1, false);
    assert!(!limited.contains("failure"), "{limited}");
    assert!(limited.contains("quiet fires"), "{limited}");
    let limited = quiet_logs_text(&[older.clone(), newer.clone()], &quiet, 2, false);
    assert!(
        !limited.contains("older failure")
            && limited.find("quiet fires").expect(&limited)
                < limited.find("newer failure").expect(&limited),
        "{limited}"
    );

    let failed = quiet_logs_text(&[older, newer], &quiet, 10, true);
    assert!(!failed.contains("quiet"), "{failed}");

    // Records that differ only in the quiet summary render apart.
    let mut other = quiet_fires(5, 2, 90);
    other.last.check = Some(check(Some(0), "something else"));
    let other_text = quiet_logs_text(&[], &other, 10, false);
    assert_ne!(other_text, only);
    assert!(other_text.contains("something else"), "{other_text}");

    // A run in flight after the quiet fires comes after their block.
    let mut launched = scheduled(100, LoopRunResult::Launched);
    launched.run_id = Some("wf_live".into());
    let text = quiet_logs_text(&[launched], &quiet, 10, false);
    let quiet_at = text.find("5 quiet fires").expect(&text);
    let launched_at = text.find("✓ launched").expect(&text);
    assert!(
        quiet_at < launched_at && text.contains("run: wf_live"),
        "{text}"
    );
}

#[test]
fn worktrees_render_and_json_show_fired_state_after_waiting_and_never_as_ready() {
    use schedule::fanout::{CheckoutCondition, CheckoutState};
    let mut view = worktree_view();
    let verdict = Verdict {
        truth: Some(true),
        readings: BTreeMap::from([
            ("pr".into(), Some("open".into())),
            ("ci".into(), Some("passed".into())),
        ]),
        unread: Default::default(),
    };
    let fired_at = Timestamp::from_second(3500).unwrap();
    view.worktrees.push(CheckoutCondition {
        checkout: "/repo/wt-durable-latch".into(),
        name: "wt-durable-latch".into(),
        state: CheckoutState::Fired {
            since: None,
            verdict: verdict.clone(),
        },
    });
    view.worktrees.push(CheckoutCondition {
        checkout: "/repo/wt-cached-latch".into(),
        name: "wt-cached-latch".into(),
        state: CheckoutState::Fired {
            since: Some(fired_at),
            verdict,
        },
    });
    let mut out = Vec::new();
    render_show(&mut out, &view, 10).unwrap();
    let compact = anstream::adapter::strip_str(std::str::from_utf8(&out).unwrap()).to_string();
    assert!(
        compact.contains("2 fired") && compact.contains("2  fired"),
        "WORKTREES heading and fold must count fired checkouts:\n{compact}"
    );
    view.all = true;
    let mut out = Vec::new();
    render_show(&mut out, &view, 10).unwrap();
    let text = anstream::adapter::strip_str(std::str::from_utf8(&out).unwrap()).to_string();
    let waiting_pos = text.find("waiting-one").expect(&text);
    let fired_pos = text.find("wt-durable-latch").expect(&text);
    assert!(
        waiting_pos < fired_pos,
        "fired rows should sort after waiting rows:\n{text}"
    );
    for row_name in ["wt-durable-latch", "wt-cached-latch"] {
        let line = text
            .lines()
            .find(|line| line.contains(row_name))
            .expect(&text);
        let cells = line.split_whitespace().take(2).collect::<Vec<_>>();
        assert_eq!(
            cells,
            [row_name, "fired"],
            "fired row must render `fired` in STATE cell:\n{line}"
        );
        assert!(
            !line.contains("ready") && line.contains("open") && line.contains("passed"),
            "fired row should show readings without ready:\n{line}"
        );
    }

    let json = serde_json::to_value(worktrees_json(&view)).unwrap();
    let rows = json.as_array().unwrap();
    let durable = rows
        .iter()
        .find(|row| row["name"] == "wt-durable-latch")
        .unwrap();
    assert_eq!(durable["state"], "fired", "{durable}");
    assert!(durable.get("since").is_none(), "{durable}");
    assert_eq!(durable["short"], serde_json::json!([]), "{durable}");
    assert_eq!(durable["readings"]["pr"], "open", "{durable}");
    let cached = rows
        .iter()
        .find(|row| row["name"] == "wt-cached-latch")
        .unwrap();
    assert_eq!(cached["state"], "fired", "{cached}");
    assert_eq!(
        cached["since"],
        serde_json::to_value(fired_at).unwrap(),
        "{cached}"
    );
}

fn cron_show_view(name: &str, cron: &str, now_secs: i64) -> ShowView {
    let now = Timestamp::from_second(now_secs).unwrap();
    let entry = TaskEntry {
        root: "/repo".into(),
        args: vec!["./scripts/job".to_owned()],
        cron: Some(cron.to_owned()),
        timeout: Some("30m".to_owned()),
        ..TaskEntry::default()
    };
    let timing = schedule::TaskTiming::evaluate(
        schedule::TaskShape::compile(name, &entry).trigger(),
        TaskSource::Config,
        None,
        Some(Timestamp::from_second(now_secs - 26).unwrap()),
        None,
        &now.to_zoned_datetime(jiff::tz::TimeZone::UTC),
    );
    ShowView {
        capacity: BTreeMap::new(),
        name: name.into(),
        kind: schedule::TaskKind::Routine,
        entry,
        source: TaskSource::Config,
        held: None,
        timing,
        status: attention::Status::Ok,
        theme: rimz::config::ThemeConfig::default(),
        timer_active: false,
        other_root: None,
        width: None,
        blocker_states: BTreeMap::new(),
        now_zoned: now.to_zoned_datetime(jiff::tz::TimeZone::UTC),
        records: Vec::new(),
        quiet: None,
        launch: None,
        heard: None,
        in_progress: None,
        backlog: None,
        condition: String::new(),
        subscriptions: Vec::new(),
        room_is_open: true,
        strike_count: 0,
        you: false,
        booker: None,
        worktrees: Vec::new(),
        worktrees_error: None,
        workflow_runs: Vec::new(),
        launches: Vec::new(),
        all: false,
    }
}

#[test]
fn show_header_status_matches_list_and_renders_cause_and_fix_by_status() {
    use rimz::harness::schedule::attention::{NoRoomKind, Status};
    use rimz::trust::{HeldItemRefusal, ItemId, ItemKind, ItemState};

    let now_secs = 1_700_000_000;
    let gone_id = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000003d44").unwrap();

    let check = |label: &str,
                 view: ShowView,
                 expected_head: &str,
                 must_contain: &[&str],
                 must_omit: &[&str],
                 review_before_grant: bool| {
        let text = show_text(&view);
        assert_eq!(
            text.lines().next().unwrap_or(""),
            expected_head,
            "[{label}] header line 1 mismatch:\n{text}"
        );
        for needle in must_contain {
            assert!(
                text.contains(needle),
                "[{label}] missing `{needle}` in:\n{text}"
            );
        }
        for needle in must_omit {
            assert!(
                !text.contains(needle),
                "[{label}] unexpected `{needle}` in:\n{text}"
            );
        }
        if review_before_grant {
            let review_pos = text.find("trust status").expect(label);
            let grant_pos = text.find("trust grant").expect(label);
            assert!(
                review_pos < grant_pos,
                "[{label}] review must precede grant:\n{text}"
            );
        }
    };

    let mut ok = cron_show_view("trunk-install", "* * * * *", now_secs);
    ok.status = Status::Ok;
    let mut ok_rec = record(now_secs - 26, LoopRunResult::Completed);
    ok_rec.duration_ms = Some(393);
    ok_rec.check = Some(CheckRecord {
        code: Some(0),
        timed_out: false,
        output: "first line\nmain has local changes; skipping\n".into(),
        output_path: Some("/tmp/out.log".into()),
        duration_ms: None,
        agent: None,
    });
    ok.quiet = Some(run_log::QuietFires {
        count: 10,
        streak: 10,
        last: ok_rec,
    });
    check(
        "ok",
        ok,
        "trunk-install · ✓ ok",
        &[
            "runs ./scripts/job",
            "every minute · due",
            "last 26s ago, took 393ms",
            "last output: main has local changes; skipping",
        ],
        &[
            "healthy",
            "loop stop",
            "LAST RUN",
            "RECENT RUNS",
            "/tmp/out.log",
        ],
        false,
    );

    let mut waiting = show_view(false);
    waiting.status = Status::Waiting;
    waiting.records.clear();
    waiting.subscriptions.clear();
    waiting.room_is_open = true;
    check(
        "waiting",
        waiting,
        "sweep · ○ waiting",
        &["when pr=open && ci=passed", "    pr=open     ✓ open"],
        &["loop stop", "healthy", "will not fire"],
        false,
    );

    let mut running = cron_show_view("sync", "0 * * * *", now_secs);
    running.status = Status::Running;
    running.in_progress = Some(InProgress::Locked(InFlightRun {
        holder: Some(RunLockInfo {
            pid: 4242,
            started_at: Timestamp::from_second(now_secs - 12).unwrap(),
        }),
        run: None,
    }));
    check(
        "running",
        running,
        "sync · ▸ running",
        &[
            "running 12s of 30m timeout",
            "→ stop it: rimz loop stop sync",
        ],
        &["will not fire"],
        false,
    );

    let mut paused = cron_show_view("dep", "0 * * * *", now_secs);
    paused.status = Status::Paused {
        until: Timestamp::from_second(now_secs + 7200).unwrap(),
    };
    check(
        "paused",
        paused,
        "dep · ○ paused",
        &["resumes in 2h"],
        &["paused until", "rimz loop enable", "loop stop", "next in"],
        false,
    );

    let mut off = cron_show_view("dep", "0 * * * *", now_secs);
    off.status = Status::Off;
    check(
        "off",
        off,
        "dep · ○ off",
        &["will not fire", "rimz loop enable dep"],
        &["loop stop", "next in"],
        false,
    );

    let mut not_enabled = cron_show_view("repo-job", "0 * * * *", now_secs);
    not_enabled.source = TaskSource::Project;
    not_enabled.status = Status::NotEnabled;
    check(
        "not-enabled",
        not_enabled,
        "repo-job · ○ off",
        &[
            "will not fire",
            "repo task, not enabled here",
            "rimz loop enable repo-job",
        ],
        &["loop stop"],
        false,
    );

    let mut struck = cron_show_view("codex-ping", "*/10 * * * *", now_secs);
    struck.other_root = Some(PathBuf::from("/other/room"));
    struck.status = Status::Disabled {
        strikes: 3,
        reason: "disabled after 3 strikes".into(),
    };
    check(
        "disabled-strikes-other-root",
        struck,
        "codex-ping · ✗ disabled",
        &[
            "will not fire",
            "disabled after 3 failures",
            "rimz --root /other/room loop enable codex-ping",
            "rimz --root /other/room loop logs codex-ping",
        ],
        &["loop stop"],
        false,
    );

    let mut trust_changed = cron_show_view("dep", "0 * * * *", now_secs);
    trust_changed.other_root = Some(PathBuf::from("/other/repo"));
    trust_changed.held = Some(HeldItemRefusal::direct(
        ItemId::new(ItemKind::Task, "dep"),
        ItemState::Changed,
        None,
        Some(PathBuf::from("/other/repo")),
    ));
    trust_changed.status = Status::NeedsTrust("task:dep changed".into());
    check(
        "needs-trust-changed-other-root",
        trust_changed,
        "dep · ⊘ needs trust",
        &[
            "will not fire",
            "⊘ task:dep changed",
            "rimz --root /other/repo trust status",
            "rimz --root /other/repo trust grant task:dep",
        ],
        &["blocked ·", "loop stop", "next in"],
        true,
    );

    let mut trust_unreadable = cron_show_view("dep", "0 * * * *", now_secs);
    trust_unreadable.held = Some(HeldItemRefusal::direct(
        ItemId::new(ItemKind::Task, "dep"),
        ItemState::Unreadable,
        Some("bad toml".into()),
        None,
    ));
    trust_unreadable.status = Status::NeedsTrust("task:dep unreadable: bad toml".into());
    check(
        "needs-trust-unreadable",
        trust_unreadable,
        "dep · ⊘ needs trust",
        &[
            "⊘ task:dep unreadable: bad toml",
            "fix readability",
            "rimz trust status",
            "rimz trust grant task:dep",
        ],
        &["blocked ·", "loop stop"],
        true,
    );

    let mut trust_reached = cron_show_view("dep", "0 * * * *", now_secs);
    trust_reached.held = Some(HeldItemRefusal::reached(
        ItemId::new(ItemKind::Task, "dep"),
        ItemId::new(ItemKind::Workflow, "land"),
        ItemState::New,
        None,
        None,
    ));
    trust_reached.status = Status::NeedsTrust("reaches workflow:land new".into());
    check(
        "needs-trust-reached",
        trust_reached,
        "dep · ⊘ needs trust",
        &[
            "⊘ reaches workflow:land new",
            "rimz trust status",
            "rimz trust grant workflow:land",
        ],
        &["blocked ·", "loop stop"],
        true,
    );

    let mut late = cron_show_view("dep", "0 * * * *", now_secs);
    late.status = Status::Late {
        missed: 47,
        capped: false,
        floor: Timestamp::from_second(now_secs - 48 * 3600).unwrap(),
    };
    check(
        "late-plain-gap",
        late,
        "dep · ! late",
        &["47 hourly slots passed without a run", "rimz loop fire dep"],
        &["loop stop", "which is gone"],
        false,
    );

    let mut late_gone = cron_show_view("trunk-install", "* * * * *", now_secs);
    late_gone.status = Status::Late {
        missed: 293,
        capped: false,
        floor: Timestamp::from_second(now_secs - 24 * 3600).unwrap(),
    };
    let mut def = record(now_secs - 60, LoopRunResult::Deferred);
    def.blocking_run = Some(gone_id);
    late_gone.records.push(def);
    check(
        "late-gone-run-deferral",
        late_gone,
        "trunk-install · ! late",
        &[
            "293 slots passed without a run",
            "each fire waits on run wf_…3d44, which is gone",
        ],
        &["loop stop", "loop fire"],
        false,
    );

    let mut failing = cron_show_view("trunk-install", "* * * * *", now_secs);
    failing.status = Status::Failing("exit 128".into());
    let mut fail = record(now_secs - 40, LoopRunResult::Failed);
    fail.duration_ms = Some(10_000);
    fail.error = Some("the command exited 128".into());
    fail.check = Some(CheckRecord {
        code: Some(128),
        timed_out: false,
        output: "fetching\ngit fetch --prune --quiet origin exited with status 128\n".into(),
        output_path: None,
        duration_ms: None,
        agent: None,
    });
    failing.records.push(fail);
    check(
        "failing",
        failing,
        "trunk-install · ✗ failing",
        &[
            "✗ exit 128: git fetch --prune --quiet origin exited with status 128",
            "→ rimz loop logs trunk-install",
        ],
        &["loop stop", "the command exited 128", "last output:"],
        false,
    );

    let mut failing_fallback = cron_show_view("trunk-install", "* * * * *", now_secs);
    failing_fallback.status = Status::Failing("1/3 strikes · exit 2".into());
    check(
        "failing-fallback-reason",
        failing_fallback,
        "trunk-install · ✗ failing",
        &["✗ 1/3 strikes · exit 2", "→ rimz loop logs trunk-install"],
        &["✗ failing ·", "loop stop"],
        false,
    );

    let mut no_room_clock = cron_show_view("dep", "0 * * * *", now_secs);
    no_room_clock.room_is_open = false;
    no_room_clock.status = Status::NoRoom(NoRoomKind::Clock);
    check(
        "no-room-clock",
        no_room_clock,
        "dep · ⊘ no room",
        &[
            "will not fire",
            "no room open and no loop timer active",
            "rimz loop timer install",
        ],
        &["loop stop"],
        false,
    );

    let mut no_room_forge = show_view(false);
    no_room_forge.room_is_open = false;
    no_room_forge.status = Status::NoRoom(NoRoomKind::Forge);
    check(
        "no-room-forge",
        no_room_forge,
        "sweep · ⊘ no room",
        &["will not fire", "sidebar"],
        &["loop stop"],
        false,
    );

    let mut invalid = cron_show_view("bad", "0 * * * *", now_secs);
    invalid.status = Status::Invalid("invalid: bad cron".into());
    check(
        "invalid",
        invalid,
        "bad · ✗ invalid",
        &["will not fire", "invalid: bad cron"],
        &["loop stop"],
        false,
    );

    let mut asking = cron_show_view("review", "0 * * * *", now_secs);
    asking.status = Status::Asking("1 run(s) waiting on you: wf_1 step 1 asking".into());
    check(
        "asking",
        asking,
        "review · ! asking",
        &["1 run(s) waiting on you"],
        &["loop stop"],
        false,
    );

    let mut needs_fix = cron_show_view("review", "0 * * * *", now_secs);
    needs_fix.status = Status::NeedsFix("missing tool".into());
    check(
        "needs-fix",
        needs_fix,
        "review · ⊘ needs fix",
        &["will not fire", "missing tool", "→ rimz doctor"],
        &["loop stop"],
        false,
    );

    let mut gone = cron_show_view("wt-job", "0 * * * *", now_secs);
    gone.status = Status::CheckoutGone("checkout feat is gone".into());
    check(
        "checkout-gone",
        gone,
        "wt-job · ✗ checkout gone",
        &["checkout feat is gone", "rimz loop remove wt-job"],
        &["loop stop"],
        false,
    );

    let mut lost = cron_show_view("watch-job", "0 * * * *", now_secs);
    lost.status = Status::Lost("watcher gone".into());
    check(
        "lost",
        lost,
        "watch-job · ✗ lost",
        &["watcher gone", "rimz loop logs watch-job"],
        &["loop stop"],
        false,
    );

    let mut pr_closed = cron_show_view("pr-job", "0 * * * *", now_secs);
    pr_closed.status = Status::PrClosed("pr closed without merging".into());
    check(
        "pr-closed",
        pr_closed,
        "pr-job · ✗ PR closed",
        &["pr closed without merging", "rimz loop remove pr-job"],
        &["loop stop"],
        false,
    );

    let mut no_forge = cron_show_view("forge-job", "0 * * * *", now_secs);
    no_forge.status = Status::NoForge("ci: no forge remote".into());
    check(
        "no-forge",
        no_forge,
        "forge-job · ✗ no forge",
        &["ci: no forge remote"],
        &["loop stop"],
        false,
    );
}

#[test]
fn show_history_joins_runs_once_keeps_workflow_only_quiet_count_and_deferred_rows() {
    let now_secs = 1_700_200_000;
    let mut view = cron_show_view("trunk-install", "* * * * *", now_secs);

    let wf_both = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000000001").unwrap();
    let wf_fail_a = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000000002").unwrap();
    let wf_fail_b = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000000003").unwrap();
    let wf_only = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000000004").unwrap();
    let wf_child = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000000005").unwrap();
    let gone_old = rimz::ids::WorkflowRunId::parse("wf_0195000000007000800000000000fefd").unwrap();
    let gone_new = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000003d44").unwrap();

    let mut def_old_1 = record(now_secs - 200_000, LoopRunResult::Deferred);
    def_old_1.blocking_run = Some(gone_old.clone());
    let mut def_old_2 = record(now_secs - 190_000, LoopRunResult::Deferred);
    def_old_2.blocking_run = Some(gone_old.clone());

    let mut fail_a = record(now_secs - 180_000, LoopRunResult::Failed);
    fail_a.run_id = Some(wf_fail_a.to_string());
    fail_a.duration_ms = Some(9_000);
    fail_a.error = Some("the command exited 128".into());
    fail_a.check = Some(CheckRecord {
        code: Some(128),
        timed_out: false,
        output: "stderr\ngit fetch failed on alpha\n".into(),
        output_path: None,
        duration_ms: None,
        agent: None,
    });

    let mut fail_b = record(now_secs - 172_800, LoopRunResult::Failed);
    fail_b.run_id = Some(wf_fail_b.to_string());
    fail_b.duration_ms = Some(10_000);
    fail_b.error = Some("the command exited 128".into());
    fail_b.check = Some(CheckRecord {
        code: Some(128),
        timed_out: false,
        output: "stderr\ngit fetch failed on beta\n".into(),
        output_path: None,
        duration_ms: None,
        agent: None,
    });

    let mut both_fire = record(now_secs - 100_000, LoopRunResult::Launched);
    both_fire.run_id = Some(wf_both.to_string());

    let mut def_new_1 = record(now_secs - 25_000, LoopRunResult::Deferred);
    def_new_1.blocking_run = Some(gone_new.clone());
    let mut def_new_2 = record(now_secs - 20_000, LoopRunResult::Deferred);
    def_new_2.blocking_run = Some(gone_new.clone());
    let mut def_new_3 = record(now_secs - 18_000, LoopRunResult::Deferred);
    def_new_3.blocking_run = Some(gone_new.clone());

    view.records = vec![
        def_old_1, def_old_2, fail_a, fail_b, both_fire, def_new_1, def_new_2, def_new_3,
    ];

    let mut quiet_last = record(now_secs - 26, LoopRunResult::Completed);
    quiet_last.duration_ms = Some(393);
    view.quiet = Some(run_log::QuietFires {
        count: 2807,
        streak: 2807,
        last: quiet_last,
    });

    let fire = rimz::ids::FireId::new(sweep_id());
    let agents = rimz::store::workflow_run::StepAgents::new(&[], &[]);
    let now = view.now_zoned.timestamp();
    let rec_both = run_record(
        &wf_both,
        &fire,
        Path::new("/repo"),
        "done",
        "step",
        now_secs - 100_030,
    );
    let rec_only = run_record(
        &wf_only,
        &fire,
        Path::new("/repo"),
        "done",
        "step",
        now_secs - 250_030,
    );
    let mut rec_child = run_record(
        &wf_child,
        &fire,
        Path::new("/repo"),
        "done",
        "step",
        now_secs - 50_030,
    );
    rec_child.parent_run = Some(wf_both.clone());
    let mut wf_rows = vec![
        list::WorkflowRunRow::of_record(&rec_both, &agents, now),
        list::WorkflowRunRow::of_record(&rec_only, &agents, now),
        list::WorkflowRunRow::of_record(&rec_child, &agents, now),
    ];
    for row in &mut wf_rows {
        let id = row.id.to_string();
        row.named(format!("rimz workflow show {id}"));
    }
    view.workflow_runs = wf_rows;

    let text = show_text(&view);
    assert!(text.contains("HISTORY (newest first)\n"), "{text}");
    assert!(!text.contains("RECENT RUNS"), "{text}");
    assert!(!text.contains("\nRUNS"), "{text}");
    assert!(
        text.contains("quiet successes: 2807 since the failure 2d ago, newest 26s ago"),
        "quiet successes must render as a count line:\n{text}"
    );
    assert!(
        !text.contains("✓ ok ×2807"),
        "quiet successes must not render as a table row:\n{text}"
    );
    assert_eq!(
        text.matches("0001").count(),
        2,
        "joined run should appear once in table plus once in workflow show hint:\n{text}"
    );
    assert!(
        text.contains("wf_…0004"),
        "workflow-only top-level run must appear in HISTORY:\n{text}"
    );
    assert!(
        !text.contains("0005"),
        "child workflow run must be excluded from HISTORY:\n{text}"
    );
    assert!(
        text.contains("git fetch failed on alpha") && text.contains("git fetch failed on beta"),
        "distinct run_ids must keep distinct failure rows with output's last line:\n{text}"
    );
    assert!(
        !text.contains("the command exited 128"),
        "output's last line must beat generic exit message:\n{text}"
    );
    assert!(
        text.contains("deferred ×3") && text.contains("waited on run wf_…3d44, gone"),
        "trailing deferred rows must be kept and folded:\n{text}"
    );
    assert!(
        text.contains("deferred ×2") && text.contains("waited on run wf_…fefd, gone"),
        "spent deferred rows must be kept and folded:\n{text}"
    );
}

#[test]
fn show_clips_one_line_fields_and_keeps_header_and_footer_under_80_columns() {
    use rimz::harness::schedule::attention::Status;
    use rimz::trust::{HeldItemRefusal, ItemId, ItemKind, ItemState};
    use unicode_width::UnicodeWidthStr;

    let now_secs = 1_700_000_000;
    let long_cmd = "uv run --no-project --script loops/dependabot/dependabot.py run --very-long-flag-that-definitely-exceeds-eighty-columns-in-terminal";
    let long_out = "idle · no uncovered failed Dependabot PRs across all repositories in this organization right now";
    let long_root =
        PathBuf::from("/very/long/workspace/path/for/organization/project-alpha-beta-gamma-delta");
    let long_dir = long_root.join("worktrees/feature-branch-with-an-unusually-long-name");

    let mut view = cron_show_view("dependabot-repair", "0 * * * *", now_secs);
    view.entry.args = vec![long_cmd.to_owned()];
    view.entry.root = long_root.clone();
    view.entry.dir = Some(long_dir);
    view.source = TaskSource::Project;
    view.other_root = Some(long_root.clone());
    view.booker = Some("@steward-very-long-handle#root (@active-badge-long-name)".into());
    view.held = Some(HeldItemRefusal::direct(
        ItemId::new(ItemKind::Task, "dependabot-repair"),
        ItemState::Changed,
        None,
        Some(long_root),
    ));
    view.status = Status::NeedsTrust("blocked · changed".into());
    let mut rec = record(now_secs - 60, LoopRunResult::Completed);
    rec.check = Some(CheckRecord {
        code: Some(0),
        timed_out: false,
        output: format!("{long_out}\n"),
        output_path: None,
        duration_ms: None,
        agent: None,
    });
    view.quiet = Some(run_log::QuietFires {
        count: 1,
        streak: 1,
        last: rec,
    });

    view.width = Some(80);
    let clipped = show_text(&view);
    for line in clipped.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("→ ") || trimmed.starts_with("full output: ") {
            assert!(
                !line.contains('…'),
                "copyable command line must not clip: `{line}`\nfull:\n{clipped}"
            );
            continue;
        }
        assert!(
            line.width() <= 80,
            "line exceeds 80 columns ({} cols): `{line}`\nfull:\n{clipped}",
            line.width()
        );
    }
    assert!(
        clipped.contains('…'),
        "expected clipping at 80 cols:\n{clipped}"
    );

    view.width = None;
    let piped = show_text(&view);
    assert!(
        piped.contains(long_cmd),
        "piped output must not clip action:\n{piped}"
    );
    assert!(
        piped.contains(long_out),
        "piped output must not clip last output:\n{piped}"
    );
}

#[test]
fn show_fanout_folds_waiting_by_blocking_term_keeps_active_expands_all_and_paints_neutral() {
    use rimz::harness::when::Verdict;
    use schedule::fanout::{CheckoutCondition, CheckoutState};

    let now_secs = 1_700_000_000;
    let mut view = show_view(true);
    view.now_zoned = Timestamp::from_second(now_secs)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    view.room_is_open = true;
    view.entry.repeat = true;
    view.status = attention::Status::Ok;
    view.entry.when = Some(vec!["pr=open && team.stage=Done".into()]);
    view.timing = schedule::TaskTiming::evaluate(
        schedule::TaskShape::compile("fan", &view.entry).trigger(),
        TaskSource::Config,
        None,
        None,
        None,
        &view.now_zoned,
    );
    view.records.clear();
    view.subscriptions.clear();

    let verdict = |pr: Option<&str>, stage: Option<&str>, truth: Option<bool>| Verdict {
        truth,
        readings: BTreeMap::from([
            ("pr".into(), pr.map(str::to_owned)),
            ("team.stage".into(), stage.map(str::to_owned)),
        ]),
        unread: Default::default(),
    };

    let wf_live = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000001111").unwrap();
    let wf_fail = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000002222").unwrap();
    let wf_done_1 = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000003333").unwrap();
    let wf_done_2 = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000004444").unwrap();
    let fire = rimz::ids::FireId::new(sweep_id());
    let agents = rimz::store::workflow_run::StepAgents::new(&[], &[]);
    let now = view.now_zoned.timestamp();
    let recs = [
        run_record(
            &wf_live,
            &fire,
            Path::new("/repo/wt-live"),
            "running",
            "s1",
            now_secs - 100,
        ),
        run_record(
            &wf_fail,
            &fire,
            Path::new("/repo/wt-fail"),
            "failed",
            "s1",
            now_secs - 200,
        ),
        run_record(
            &wf_done_1,
            &fire,
            Path::new("/repo/wt-done-1"),
            "done",
            "s1",
            now_secs - 300,
        ),
        run_record(
            &wf_done_2,
            &fire,
            Path::new("/repo/wt-done-2"),
            "done",
            "s1",
            now_secs - 400,
        ),
    ];
    view.workflow_runs = recs
        .iter()
        .map(|rec| list::WorkflowRunRow::of_record(rec, &agents, now))
        .collect();

    let mut block_rec = record(now_secs - 50, LoopRunResult::TakeoverBlocked);
    block_rec.checkout = Some("/repo/wt-blocked".into());
    block_rec.error = Some("dirty tree".into());
    view.records.push(block_rec);

    view.worktrees = vec![
        CheckoutCondition {
            checkout: "/repo/wt-blocked".into(),
            name: "wt-blocked".into(),
            state: CheckoutState::Ready {
                since: Timestamp::from_second(now_secs - 60).unwrap(),
                verdict: verdict(Some("open"), Some("Done"), Some(true)),
            },
        },
        CheckoutCondition {
            checkout: "/repo/wt-ready".into(),
            name: "wt-ready".into(),
            state: CheckoutState::Ready {
                since: Timestamp::from_second(now_secs - 60).unwrap(),
                verdict: verdict(Some("open"), Some("Done"), Some(true)),
            },
        },
        CheckoutCondition {
            checkout: "/repo/wt-holding".into(),
            name: "wt-holding".into(),
            state: CheckoutState::Holding {
                since: Timestamp::from_second(now_secs - 30).unwrap(),
                hold: Duration::from_secs(180),
                verdict: verdict(Some("open"), Some("Done"), Some(true)),
            },
        },
        CheckoutCondition {
            checkout: "/repo/wt-live".into(),
            name: "wt-live".into(),
            state: CheckoutState::Workflow {
                at: Timestamp::from_second(now_secs - 100).unwrap(),
                run: wf_live,
            },
        },
        CheckoutCondition {
            checkout: "/repo/wt-fail".into(),
            name: "wt-fail".into(),
            state: CheckoutState::Workflow {
                at: Timestamp::from_second(now_secs - 200).unwrap(),
                run: wf_fail,
            },
        },
        CheckoutCondition {
            checkout: "/repo/wt-merged-1".into(),
            name: "wt-merged-1".into(),
            state: CheckoutState::Waiting {
                verdict: verdict(Some("merged"), Some("Done"), Some(false)),
            },
        },
        CheckoutCondition {
            checkout: "/repo/wt-merged-2".into(),
            name: "wt-merged-2".into(),
            state: CheckoutState::Waiting {
                verdict: verdict(Some("merged"), Some("Plan"), Some(false)),
            },
        },
        CheckoutCondition {
            checkout: "/repo/wt-none".into(),
            name: "wt-none".into(),
            state: CheckoutState::Waiting {
                verdict: verdict(Some("none"), Some("Plan"), Some(false)),
            },
        },
        CheckoutCondition {
            checkout: "/repo/wt-unread".into(),
            name: "wt-unread".into(),
            state: CheckoutState::Unknown {
                verdict: verdict(Some("open"), None, None),
            },
        },
        CheckoutCondition {
            checkout: "/repo/wt-fired".into(),
            name: "wt-fired".into(),
            state: CheckoutState::Fired {
                since: Some(Timestamp::from_second(now_secs - 500).unwrap()),
                verdict: verdict(Some("open"), Some("Done"), Some(true)),
            },
        },
        CheckoutCondition {
            checkout: "/repo/wt-done-1".into(),
            name: "wt-done-1".into(),
            state: CheckoutState::Workflow {
                at: Timestamp::from_second(now_secs - 300).unwrap(),
                run: wf_done_1,
            },
        },
        CheckoutCondition {
            checkout: "/repo/wt-done-2".into(),
            name: "wt-done-2".into(),
            state: CheckoutState::Workflow {
                at: Timestamp::from_second(now_secs - 400).unwrap(),
                run: wf_done_2,
            },
        },
    ];

    let compact = show_text(&view);
    let worktrees_section = compact.split("\nHISTORY").next().unwrap_or(&compact);
    for active in ["wt-blocked", "wt-ready", "wt-holding", "wt-live", "wt-fail"] {
        assert!(
            worktrees_section.contains(active),
            "active/problem row `{active}` must stay visible:\n{compact}"
        );
    }
    for folded in ["wt-merged-1", "wt-merged-2", "wt-fired", "wt-done-2"] {
        assert!(
            !worktrees_section.contains(folded),
            "waiting/finished row `{folded}` must fold by default:\n{compact}"
        );
    }
    assert!(
        compact.contains("2  waiting: pr=merged"),
        "waiting rows must fold by blocking (term, reading):\n{compact}"
    );
    assert!(
        compact.contains("1  waiting: pr=none"),
        "distinct blocking reading gets its own fold line:\n{compact}"
    );
    assert!(
        compact.contains("1  waiting: team.stage not read"),
        "unknown blocking term folds generically:\n{compact}"
    );
    assert!(
        compact.contains("1  fired") && compact.contains("2  launched: 2 done"),
        "fired and finished-launched rows must fold:\n{compact}"
    );
    assert!(
        compact.contains("rimz loop show sweep --all"),
        "folded worktrees must offer --all:\n{compact}"
    );

    view.all = true;
    let mut raw = Vec::new();
    render_show(&mut raw, &view, 10).unwrap();
    let expanded_ansi = String::from_utf8(raw).unwrap();
    let expanded = anstream::adapter::strip_str(&expanded_ansi).to_string();
    for row in [
        "wt-merged-1",
        "wt-merged-2",
        "wt-none",
        "wt-unread",
        "wt-fired",
        "wt-done-1",
        "wt-done-2",
    ] {
        assert!(
            expanded.contains(row),
            "--all must expand `{row}`:\n{expanded}"
        );
    }
    let merged_line = expanded
        .lines()
        .find(|line| line.contains("wt-merged-1"))
        .expect(&expanded);
    assert!(
        merged_line.contains("· merged") && !merged_line.contains("✗ merged"),
        "neutral non-match in worktrees must use `·`, not `✗`:\n{merged_line}"
    );
    let alarm_render = ui::palette::alarm().render().to_string();
    let merged_ansi = expanded_ansi
        .lines()
        .find(|line| line.contains("wt-merged-1"))
        .expect(&expanded_ansi);
    assert!(
        merged_ansi.contains(&ui::paint(
            ui::status::role(ui::status::StateRole::Neutral),
            "· merged"
        )) && !merged_ansi.contains(&format!("{alarm_render}· merged")),
        "neutral non-match must be painted neutral, not failed:\n{merged_ansi:?}"
    );

    let expr =
        rimz::harness::when::WhenExpr::parse(&["pr=open && window.5h.left>=40".into()]).unwrap();
    let reset_at = Timestamp::from_second(now_secs + 3600).unwrap();
    let reading = crate::cli::wake_view::ConditionReading {
        verdict: Verdict {
            truth: Some(false),
            readings: BTreeMap::from([
                ("pr".into(), Some("merged".into())),
                ("window.5h.left".into(), Some("10".into())),
            ]),
            unread: Default::default(),
        },
        unread: Default::default(),
        resets: BTreeMap::from([("window.5h.left".into(), reset_at)]),
    };
    let mut terms_raw = Vec::new();
    condition::write_terms(&mut terms_raw, &expr, &reading, &jiff::tz::TimeZone::UTC).unwrap();
    let terms_text =
        anstream::adapter::strip_str(std::str::from_utf8(&terms_raw).unwrap()).to_string();
    assert!(
        terms_text.contains("pr=open   · merged") && !terms_text.contains("✗ merged"),
        "condition::write_terms must paint neutral non-match with `·`:\n{terms_text}"
    );
    assert!(
        terms_text.contains("window.5h.left>=40   · 10 (resets "),
        "window reset must stay attached to unmet neutral term:\n{terms_text}"
    );
}

#[test]
fn show_footer_rules_cover_dir_booker_and_logs_link() {
    let now_secs = 1_700_000_000;
    let mut view = cron_show_view("job", "0 * * * *", now_secs);
    view.entry.dir = Some(PathBuf::from("/repo"));
    let no_history = show_text(&view);
    assert!(
        !no_history.contains("  dir "),
        "dir equal to root must be omitted:\n{no_history}"
    );
    assert!(!no_history.contains("booked by"), "{no_history}");
    assert!(
        !no_history.contains("full output:"),
        "no fire log means no logs link:\n{no_history}"
    );

    view.entry.dir = Some(PathBuf::from("/repo/sub"));
    view.booker = Some("@steward#root".into());
    view.other_root = Some(PathBuf::from("/repo"));
    view.records
        .push(record(now_secs - 60, LoopRunResult::Completed));
    let with_all = show_text(&view);
    assert!(with_all.contains("dir /repo/sub"), "{with_all}");
    assert!(with_all.contains("booked by @steward#root"), "{with_all}");
    assert!(
        with_all.contains("full output: rimz --root /repo loop logs job"),
        "{with_all}"
    );

    view.source = TaskSource::Project;
    let project = show_text(&view);
    assert!(
        project.contains("from /repo/.rimz/config.toml"),
        "{project}"
    );

    view.source = TaskSource::Instance;
    let instance = show_text(&view);
    assert!(
        instance.contains("from ") && instance.contains("records/loop-instances.json"),
        "{instance}"
    );
}

#[test]
fn record_forensics_paints_muted_error_and_alarm_failed_check_output() {
    let mut rec = record(100, LoopRunResult::Failed);
    rec.error = Some("command failed".into());
    rec.check = Some(CheckRecord {
        code: Some(2),
        timed_out: false,
        output: "boom line\nsecond line\n".into(),
        output_path: None,
        duration_ms: None,
        agent: None,
    });
    let mut out = Vec::new();
    run_report::write_record_forensics(
        &mut out,
        None,
        &rec,
        None,
        ui::prose::Prose::Raw,
        run_report::Forensics::Full,
    )
    .unwrap();
    let ansi = String::from_utf8(out).unwrap();
    assert!(
        ansi.contains(&ui::paint(ui::palette::muted(), "  error:")),
        "error label must be muted:\n{ansi:?}"
    );
    assert!(
        ansi.contains(&ui::paint(ui::palette::alarm(), "boom line")),
        "failed check first line must use alarm style:\n{ansi:?}"
    );
}

#[test]
fn show_hides_recordless_quiet_shell_success_and_omits_workflow_show_hint() {
    use rimz::harness::schedule::task_record::{FireMark, ScopeKind};

    let now_secs = 1_700_000_000;
    let now = Timestamp::from_second(now_secs).unwrap();
    let mut view = cron_show_view("trunk-install", "* * * * *", now_secs);
    let quiet_run = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000009a1b").unwrap();
    let other_run = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000009a2c").unwrap();
    let mut quiet_last = record(now_secs - 10, LoopRunResult::Completed);
    quiet_last.run_id = Some(quiet_run.to_string());
    view.quiet = Some(run_log::QuietFires {
        count: 5,
        streak: 5,
        last: quiet_last,
    });

    let task = sweep_id();
    let mut task_rec = sweep_record();
    for (checkout, run, at) in [
        ("/repo", &quiet_run, now_secs - 10),
        ("/repo/wt-b", &other_run, now_secs - 70),
    ] {
        task_rec.marks.insert(
            PathBuf::from(checkout),
            FireMark {
                fire: rimz::ids::FireId::new(task),
                at: Timestamp::from_second(at).unwrap(),
                booked_by: Vec::new(),
                on: None,
                report: None,
                once: false,
                run: Some(run.clone()),
                scope: ScopeKind::Project,
                result: Some(LoopRunResult::Completed),
                kind: None,
                target: None,
                manual: false,
                opener: None,
                child: None,
            },
        );
    }
    let agents = rimz::store::workflow_run::StepAgents::new(&[], &[]);
    let mut rows = list::WorkflowRunRow::for_show(&[], Some((task, &task_rec)), &agents, now);
    #[derive(clap::Parser)]
    struct Flags {
        #[command(flatten)]
        globals: GlobalFlags,
    }
    let globals = <Flags as clap::Parser>::parse_from(["rimz"]).globals;
    name_workflow_runs(&mut rows, Path::new("/repo"), &globals);
    let json = serde_json::to_value(&rows).unwrap();
    assert_eq!(json.as_array().unwrap().len(), 2, "{json}");
    assert!(
        rows.iter().all(|row| row.command.is_none()),
        "recordless rows must not carry a workflow show command"
    );
    view.workflow_runs = rows;

    let text = show_text(&view);
    assert!(
        text.contains("quiet successes: 5, newest 10s ago"),
        "{text}"
    );
    assert!(!text.contains("✓ done"), "{text}");
    assert!(!text.contains(&short_run_id(&quiet_run)), "{text}");
    assert!(!text.contains(&short_run_id(&other_run)), "{text}");
    assert!(!text.contains("workflow show"), "{text}");
}

#[test]
fn show_waiting_capacity_held_prints_capacity_cause_without_timeout_or_stop_hint() {
    let now_secs = 1_700_000_000;
    let since = Timestamp::from_second(now_secs - 30).unwrap();
    let mut view = cron_show_view("sweep", "0 * * * *", now_secs);
    view.entry.timeout = Some("1m".into());
    view.status = attention::Status::Waiting;
    view.in_progress = Some(InProgress::Run {
        since,
        executing: false,
    });
    let wf_id = rimz::ids::WorkflowRunId::new();
    let fire = rimz::ids::FireId::new(sweep_id());
    let mut rec = run_record(
        &wf_id,
        &fire,
        Path::new("/repo"),
        "running",
        "step",
        now_secs - 30,
    );
    rec.open.get_mut(&1).unwrap().work = rimz::store::workflow_run::Work::Held {
        since,
        hold: rimz::store::workflow_run::Hold::Room {
            reason: "claude: no capacity (your check)".into(),
            kind: Some(rimz::ids::HoldKind::Capacity),
            key: None,
        },
    };
    view.capacity = list::capacity_waits(&[rec], Some(sweep_id()))
        .map(|(checkout, wait)| (checkout.to_path_buf(), wait))
        .collect();
    let phrase = view
        .capacity
        .values()
        .next()
        .unwrap()
        .text(Timestamp::from_second(now_secs).unwrap());

    let text = show_text(&view);
    assert!(text.starts_with("sweep · ○ waiting\n"), "{text}");
    assert!(
        text.contains(&format!(
            "  ○ {phrase} · claude: no capacity (your check)\n"
        )),
        "{text}"
    );
    assert_eq!(
        text.matches("claude: no capacity (your check)").count(),
        1,
        "{text}"
    );
    assert!(!text.contains("of 1m timeout"), "{text}");
    assert!(!text.contains("loop stop"), "{text}");
}

#[test]
fn show_late_each_worktree_omits_loop_fire_hint() {
    let now_secs = 1_700_000_000;
    let mut view = cron_show_view("wt-cron", "0 * * * *", now_secs);
    view.entry.each_worktree = true;
    view.status = attention::Status::Late {
        missed: 4,
        capped: false,
        floor: Timestamp::from_second(now_secs - 5 * 3600).unwrap(),
    };
    let text = show_text(&view);
    assert!(text.starts_with("wt-cron · ! late\n"), "{text}");
    assert!(
        text.contains("4 hourly slots passed without a run"),
        "{text}"
    );
    assert!(!text.contains("loop fire"), "{text}");
}

#[test]
fn show_never_clips_copyable_command_lines_at_narrow_width() {
    use rimz::trust::{HeldItemRefusal, ItemId, ItemKind, ItemState};

    let now_secs = 1_700_000_000;
    let now = Timestamp::from_second(now_secs).unwrap();
    let long_root =
        PathBuf::from("/very/long/workspace/path/for/organization/project-alpha-beta-gamma-delta");
    let prefix = crate::cli::workflow_view::resolve::rimz_prefix(Some(&long_root));

    let mut trust_view = cron_show_view("dependabot-repair", "0 * * * *", now_secs);
    trust_view.other_root = Some(long_root.clone());
    trust_view.held = Some(HeldItemRefusal::direct(
        ItemId::new(ItemKind::Task, "dependabot-repair"),
        ItemState::Changed,
        None,
        Some(long_root.clone()),
    ));
    trust_view.status = attention::Status::NeedsTrust("task:dependabot-repair changed".into());
    trust_view.width = Some(60);
    let trust_text = show_text(&trust_view);
    assert!(
        trust_text.contains(&format!("  → review: {prefix} trust status\n")),
        "{trust_text}"
    );
    assert!(
        trust_text.contains(&format!(
            "  → then: {prefix} trust grant task:dependabot-repair\n"
        )),
        "{trust_text}"
    );

    let mut failing_view = cron_show_view("dependabot-repair", "0 * * * *", now_secs);
    failing_view.other_root = Some(long_root.clone());
    failing_view.status = attention::Status::Failing("exit 1".into());
    failing_view.width = Some(60);
    let failing_text = show_text(&failing_view);
    assert!(
        failing_text.contains(&format!("  → {prefix} loop logs dependabot-repair\n")),
        "{failing_text}"
    );

    let mut history_view = cron_show_view("dependabot-repair", "0 * * * *", now_secs);
    history_view.other_root = Some(long_root.clone());
    history_view.width = Some(60);
    let wf_id = rimz::ids::WorkflowRunId::parse("wf_0195000000007000800000000000abcd").unwrap();
    let fire = rimz::ids::FireId::new(sweep_id());
    let agents = rimz::store::workflow_run::StepAgents::new(&[], &[]);
    let wf_rec = run_record(&wf_id, &fire, &long_root, "done", "step", now_secs - 120);
    let mut wf_row = list::WorkflowRunRow::of_record(&wf_rec, &agents, now);
    let wf_cmd = format!("{prefix} workflow show {wf_id}");
    wf_row.named(wf_cmd.clone());
    history_view.workflow_runs.push(wf_row);
    history_view.quiet = Some(run_log::QuietFires {
        count: 1,
        streak: 1,
        last: record(now_secs - 60, LoopRunResult::Completed),
    });
    let history_text = show_text(&history_view);
    assert!(
        history_text.contains(&format!("  → {wf_cmd}\n")),
        "{history_text}"
    );
    assert!(
        history_text.contains(&format!(
            "  full output: {prefix} loop logs dependabot-repair\n"
        )),
        "{history_text}"
    );

    let mut wt_view = workflow_view();
    wt_view.other_root = Some(long_root.clone());
    wt_view.width = Some(60);
    let wt_text = show_text(&wt_view);
    assert!(
        wt_text.contains(&format!(
            "  → all worktrees: {prefix} loop show sweep --all\n"
        )),
        "{wt_text}"
    );
}

#[test]
fn show_due_schedule_prints_due_not_next_due() {
    let now_secs = 1_700_000_000;
    let mut view = cron_show_view("due-cron", "* * * * *", now_secs);
    view.timing = schedule::TaskTiming::evaluate(
        schedule::TaskShape::compile("due-cron", &view.entry).trigger(),
        TaskSource::Config,
        None,
        Some(Timestamp::from_second(now_secs - 120).unwrap()),
        None,
        &view.now_zoned,
    );
    assert!(
        matches!(view.timing.state(), schedule::TaskTimingState::Due(_)),
        "{:?}",
        view.timing.state()
    );
    let text = show_text(&view);
    assert!(text.contains("every minute · due"), "{text}");
    assert!(!text.contains("next due"), "{text}");
}

#[test]
fn show_last_started_uses_workflow_created_at_not_ended_at_and_matches_list() {
    let now_secs = 1_700_000_000;
    let now = Timestamp::from_second(now_secs).unwrap();
    let mut view = cron_show_view("wf-cron", "0 * * * *", now_secs);
    let wf_id = rimz::ids::WorkflowRunId::parse("wf_01950000000070008000000000001234").unwrap();
    let fire = rimz::ids::FireId::new(sweep_id());
    let agents = rimz::store::workflow_run::StepAgents::new(&[], &[]);
    let mut wf_rec = run_record(
        &wf_id,
        &fire,
        Path::new("/repo"),
        "done",
        "step",
        now_secs - 600,
    );
    if let Some(ended) = wf_rec.ended.as_mut() {
        ended.at = Timestamp::from_second(now_secs - 60).unwrap();
    }
    view.workflow_runs
        .push(list::WorkflowRunRow::of_record(&wf_rec, &agents, now));
    let text = show_text(&view);
    assert!(
        text.contains("last 10m ago, took 9m"),
        "show must use workflow created_at (10m ago), not ended.at (1m ago):\n{text}"
    );

    let mut mark_only = cron_show_view("mark-cron", "0 * * * *", now_secs);
    mark_only.launch = Some(rimz::harness::schedule::task_record::FireMark {
        fire: rimz::ids::FireId::new(sweep_id()),
        at: Timestamp::from_second(now_secs - 180).unwrap(),
        booked_by: Vec::new(),
        on: None,
        report: None,
        once: false,
        run: None,
        scope: rimz::harness::schedule::task_record::ScopeKind::Project,
        result: Some(LoopRunResult::Completed),
        kind: None,
        target: None,
        manual: false,
        opener: None,
        child: None,
    });
    let mark_text = show_text(&mark_only);
    assert!(
        mark_text.contains("last 3m ago"),
        "show must include launch mark in last started:\n{mark_text}"
    );
}
