use serde_json::json;

use super::*;

fn home() -> (
    tempfile::TempDir,
    crate::disk::paths::StatePaths,
    WorkflowRunPaths,
) {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::disk::paths::StatePaths::for_project_root_under(
        &dir.path().join("project"),
        dir.path(),
    )
    .unwrap();
    std::fs::create_dir_all(state.workspace_lock.parent().unwrap()).unwrap();
    let paths = state.workflow_run(&WorkflowRunId::new());
    (dir, state, paths)
}

fn record(id: WorkflowRunId) -> Record {
    Record {
        origin: Origin::Script("return 1".to_owned()),
        ..Record::sample(id, Path::new("/checkout"))
    }
}

fn line(number: u64, result: Value) -> AnswerLine {
    AnswerLine {
        number,
        parent: None,
        block: "now".to_owned(),
        digest: "d".to_owned(),
        phase: None,
        summary: String::new(),
        opened: None,
        at: Timestamp::UNIX_EPOCH,
        input: None,
        attempts: None,
        agent: None,
        seats: Vec::new(),
        board: None,
        at_timeout: None,
        last_look: None,
        dropped: Vec::new(),
        launch_refused: false,
        settled: Settled::Result(result),
    }
}

fn created(
    state: &crate::disk::paths::StatePaths,
    paths: &WorkflowRunPaths,
) -> (Record, WorkspaceLock) {
    let guard = WorkspaceLock::acquire(&state.workspace_lock).unwrap();
    let staged = paths.home.with_extension("staged");
    std::fs::create_dir_all(&staged).unwrap();
    let id = WorkflowRunId::parse(paths.home.file_name().unwrap().to_str().unwrap()).unwrap();
    let first = record(id);
    create(&staged, paths, &first, &guard).unwrap();
    (first, guard)
}

#[test]
fn a_line_past_the_recorded_length_is_cut_before_the_next_append() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let one = commit(
        &paths,
        &first,
        first.clone(),
        &[line(1, json!(1))],
        &[],
        &[],
        &guard,
    )
    .unwrap();
    crate::disk::atomic::append_record_bytes(&paths.answers(1), b"{\"torn\":").unwrap();
    let two = commit(
        &paths,
        &one,
        one.clone(),
        &[line(2, json!(2))],
        &[],
        &[],
        &guard,
    )
    .unwrap();
    let numbers: Vec<u64> = answers(&paths, &two)
        .unwrap()
        .iter()
        .map(|line| line.number)
        .collect();
    assert_eq!(numbers, [1, 2]);
    assert_eq!(two.log.lines, 2);
    assert_eq!(
        std::fs::metadata(paths.answers(1)).unwrap().len(),
        two.log.length
    );
}

#[test]
fn a_file_shorter_than_its_record_is_refused() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let one = commit(
        &paths,
        &first,
        first.clone(),
        &[line(1, json!(1))],
        &[],
        &[],
        &guard,
    )
    .unwrap();
    crate::disk::atomic::truncate_file(&paths.answers(1), 3).unwrap();
    let refused = commit(
        &paths,
        &one,
        one.clone(),
        &[line(2, json!(2))],
        &[],
        &[],
        &guard,
    );
    assert!(
        matches!(refused, Err(WorkflowRunStoreErr::Short { recorded, found: 3, .. }) if recorded == one.log.length),
        "{refused:?}"
    );
    assert!(matches!(
        answers(&paths, &one),
        Err(WorkflowRunStoreErr::Short { found: 3, .. })
    ));
}

#[test]
fn a_record_of_another_version_is_refused_before_it_decodes() {
    let (_dir, state, paths) = home();
    created(&state, &paths);
    std::fs::write(&paths.record, br#"{"version": 2, "shape": "unknown"}"#).unwrap();
    let error = load(&paths).unwrap_err();
    assert!(
        matches!(error, WorkflowRunStoreErr::Version { version: 2, .. }),
        "{error}"
    );
    assert!(error.to_string().ends_with(
        "has record version 2, written by another RimZ version; this RimZ reads only version 1"
    ));
}

#[test]
fn a_strict_listing_fails_on_a_record_the_best_effort_one_skips() {
    let (_dir, state, paths) = home();
    created(&state, &paths);
    std::fs::write(&paths.record, br#"{"version": 2}"#).unwrap();
    assert!(list(&state).unwrap().is_empty());
    let error = list_strict(&state).unwrap_err();
    assert!(
        matches!(error, WorkflowRunStoreErr::Version { version: 2, .. }),
        "{error}"
    );
}

#[test]
fn the_tick_wakes_a_run_until_it_ended_owing_nothing() {
    let ended = Some(Ended {
        ending: Ending::Canceled,
        at: Timestamp::UNIX_EPOCH,
        open: Vec::new(),
    });
    let stop = Stop::Process {
        process: Process {
            pid: 7,
            start: None,
        },
    };
    let mut ticks = Vec::new();
    for (ended, report, owed) in [
        (None, false, vec![]),
        (ended.clone(), true, vec![]),
        (ended.clone(), false, vec![stop]),
        (ended, false, vec![]),
    ] {
        let run = Record {
            ended,
            report,
            owed,
            ..record(WorkflowRunId::new())
        };
        ticks.push(run.needs_tick());
    }
    assert_eq!(ticks, [true, true, true, false]);
}

#[test]
fn a_link_that_leaves_the_directory_refuses_the_copy() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("flow");
    std::fs::create_dir_all(origin.join("checks")).unwrap();
    std::fs::write(origin.join("workflow.js"), "return 1").unwrap();
    std::fs::write(dir.path().join("secret"), "s").unwrap();
    std::os::unix::fs::symlink(dir.path().join("secret"), origin.join("checks/leak")).unwrap();
    let outcome = Sealed {
        name: "workflow.js".to_owned(),
        origin_dir: Some(origin.clone()),
        directory: true,
        sealed_root: None,
        sealed_rel: None,
        tier: Some(crate::agents::WorkflowTier::Doorway),
        refusal: None,
    };
    let at = dir.path().join("files/1/root");
    let error = seal(&at, &outcome, SealFrom::Dir(&origin)).unwrap_err();
    assert!(
        matches!(&error, WorkflowRunStoreErr::Link { link } if *link == origin.join("checks/leak")),
        "{error}"
    );
    assert!(!at.exists());
    assert_eq!(
        std::fs::read_dir(dir.path().join("files/1"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn a_link_inside_the_directory_is_copied_as_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("flow");
    std::fs::create_dir_all(origin.join("checks")).unwrap();
    std::fs::write(origin.join("workflow.js"), "return 1").unwrap();
    std::fs::write(origin.join("checks/a.py"), "a").unwrap();
    std::os::unix::fs::symlink("a.py", origin.join("checks/b.py")).unwrap();
    let outcome = Sealed {
        name: "workflow.js".to_owned(),
        origin_dir: Some(origin.clone()),
        directory: true,
        sealed_root: None,
        sealed_rel: None,
        tier: Some(crate::agents::WorkflowTier::Machine),
        refusal: None,
    };
    let at = dir.path().join("files/1/root");
    assert_eq!(
        seal(&at, &outcome, SealFrom::Dir(&origin)).unwrap(),
        outcome
    );
    assert_eq!(
        std::fs::read_to_string(copy_dir(&at).join("checks/b.py")).unwrap(),
        "a"
    );
    assert_eq!(sealed(&at).unwrap(), Some(outcome));
}

#[test]
fn pre_tier_sealed_copy_decodes_with_none_tier() {
    let legacy: Sealed = serde_json::from_value(json!({
        "name": "workflow.js",
        "origin_dir": "/repo/.rimz/workflows/ship",
        "directory": true,
        "sealed_root": "root",
        "sealed_rel": ""
    }))
    .unwrap();
    assert_eq!(legacy.tier, None);
    assert_eq!(legacy.sealed_root.as_deref(), Some("root"));
    let round_trip: Sealed = serde_json::from_value(
        serde_json::to_value(Sealed {
            tier: Some(crate::agents::WorkflowTier::Repo),
            ..legacy
        })
        .unwrap(),
    )
    .unwrap();
    assert_eq!(round_trip.tier, Some(crate::agents::WorkflowTier::Repo));
}

#[test]
fn a_large_result_round_trips_through_a_file() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let large = json!({ "text": "x".repeat(LINE_RESULT_CAP) });
    let next = commit(
        &paths,
        &first,
        first.clone(),
        &[line(1, large.clone())],
        &[],
        &[],
        &guard,
    )
    .unwrap();
    assert!(
        next.log.length < 1024,
        "the line holds the file's path, not the result"
    );
    assert_eq!(
        answers(&paths, &next).unwrap()[0].settled,
        Settled::Result(large)
    );
}

#[test]
fn a_generation_the_record_does_not_name_is_removed() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let one = commit(
        &paths,
        &first,
        first.clone(),
        &[line(1, json!(1))],
        &[],
        &[],
        &guard,
    )
    .unwrap();
    std::fs::create_dir_all(paths.files(1)).unwrap();
    std::fs::create_dir_all(paths.files(2).join("root")).unwrap();
    std::fs::write(paths.answers(2), "stale").unwrap();
    std::fs::create_dir_all(paths.results()).unwrap();
    let (kept, stale) = (
        paths.results().join("1.1.json"),
        paths.results().join("2.1.json"),
    );
    std::fs::write(&kept, "1").unwrap();
    std::fs::write(&stale, "1").unwrap();
    remove_stale(&paths, &one, &guard).unwrap();
    assert!(!paths.answers(2).exists());
    assert!(!paths.files(2).exists());
    assert!(!stale.exists());
    assert!(paths.answers(1).exists() && paths.files(1).exists() && kept.exists());
}

#[test]
fn the_journal_reads_only_what_its_record_covers() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let entry = Entry {
        at: Timestamp::UNIX_EPOCH,
        event: Event::Log {
            after: 0,
            text: "hello".to_owned(),
        },
    };
    let next = commit(
        &paths,
        &first,
        first.clone(),
        &[],
        &[],
        std::slice::from_ref(&entry),
        &guard,
    )
    .unwrap();
    crate::disk::atomic::append_record_bytes(&paths.journal, b"{\"at\":").unwrap();
    assert_eq!(journal(&paths, &next).unwrap(), [entry]);
}

#[test]
fn args_null_round_trips_apart_from_no_args() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let null = Record {
        args: Some(Value::Null),
        ..first.clone()
    };
    commit(&paths, &first, null, &[], &[], &[], &guard).unwrap();
    assert_eq!(load(&paths).unwrap().unwrap().args, Some(Value::Null));
    let none = load(&paths).unwrap().unwrap();
    commit(&paths, &none, first.clone(), &[], &[], &[], &guard).unwrap();
    assert_eq!(load(&paths).unwrap().unwrap().args, None);
}

#[test]
fn a_starter_round_trips_and_a_record_without_one_was_started_by_hand() {
    let mut started = record(WorkflowRunId::new());
    started.starter = Starter::Task {
        task: "land".to_owned(),
        fire: crate::ids::FireId::new(&crate::ids::TaskId::new()),
        evidence: Some("manual".to_owned()),
        facts: json!({"trigger": "manual"}),
        manual: true,
        booked_by: Vec::new(),
        booked_tier: None,
        on: Some(crate::config::CheckOn::Fail),
    };
    started.depth = 2;
    started.report = true;
    let value = serde_json::to_value(&started).unwrap();
    assert!(
        value["starter"].get("booked_tier").is_none(),
        "{}",
        value["starter"]
    );
    assert!(value.get("booked_tier").is_none(), "{value}");
    assert_eq!(
        serde_json::from_value::<Record>(value.clone()).unwrap(),
        started
    );
    assert!(started.starter.allows_repo());

    let mut machine = started.clone();
    machine.booked_tier = Some(crate::agents::WorkflowTier::Machine);
    if let Starter::Task { booked_tier, .. } = &mut machine.starter {
        *booked_tier = Some(crate::agents::WorkflowTier::Machine);
    }
    assert!(!machine.starter.allows_repo());
    let machine_value = serde_json::to_value(&machine).unwrap();
    assert_eq!(machine_value["booked_tier"], json!("machine"));
    assert_eq!(machine_value["starter"]["booked_tier"], json!("machine"));
    assert_eq!(
        serde_json::from_value::<Record>(machine_value).unwrap(),
        machine
    );

    let mut doorway = started.clone();
    if let Starter::Task { booked_tier, .. } = &mut doorway.starter {
        *booked_tier = Some(crate::agents::WorkflowTier::Repo);
    }
    assert!(doorway.starter.allows_repo());
    let doorway_value = serde_json::to_value(&doorway).unwrap();
    assert_eq!(doorway_value["starter"]["booked_tier"], json!("repo"));
    assert_eq!(
        serde_json::from_value::<Record>(doorway_value).unwrap(),
        doorway
    );
    let mut bare = value;
    for key in ["starter", "booked_tier", "depth", "report"] {
        bare.as_object_mut().unwrap().remove(key);
    }
    let read: Record = serde_json::from_value(bare).unwrap();
    assert_eq!(
        (read.starter, read.booked_tier, read.depth, read.report),
        (Starter::Hand, None, 0, false)
    );
    let agent = |detach| Starter::Agent {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        launch: "launch_1".into(),
        detach,
    };
    assert_eq!(
        [
            agent(false).owed(),
            agent(true).owed(),
            Starter::Hand.owed()
        ],
        [true, false, false]
    );
}

#[test]
fn a_run_holds_only_the_open_attempt_of_a_starting_or_launched_step() {
    let mut record = record(WorkflowRunId::new());
    let pin = Pin {
        run: record.id.clone(),
        step: 1,
        attempt: 2,
    };
    assert!(!record.holds(&pin), "no step is open");
    record.open.insert(
        1,
        OpenStep {
            number: 1,
            parent: None,
            block: "agent".to_owned(),
            object: Value::Null,
            digest: String::new(),
            phase: None,
            summary: String::new(),
            opened: Timestamp::UNIX_EPOCH,
            attempt: 2,
            expires: None,
            paused: None,
            work: Work::Launch {
                launches: vec!["run".to_owned()],
                handle: None,
            },
            last_look: None,
        },
    );
    assert!(record.holds(&pin));
    assert!(
        !record.holds(&Pin {
            attempt: 1,
            ..pin.clone()
        }),
        "an earlier attempt"
    );
    assert!(
        !record.holds(&Pin {
            run: WorkflowRunId::new(),
            ..pin.clone()
        }),
        "another run's step"
    );
    record.open.get_mut(&1).unwrap().work = Work::Due;
    assert!(!record.holds(&pin), "a step waiting to start again");
    record.open.get_mut(&1).unwrap().work = Work::Starting {
        starter: Process {
            pid: 1,
            start: None,
        },
    };
    assert!(record.holds(&pin));
    record.ended = Some(Ended {
        ending: Ending::Canceled,
        at: Timestamp::UNIX_EPOCH,
        open: Vec::new(),
    });
    assert!(!record.holds(&pin), "an ended run");
}

#[test]
fn a_team_step_waits_on_the_user_when_any_of_its_seats_asks() {
    let checkout = Path::new("/repo");
    let mut leader = crate::testkit::agent_state("claude", "leader", Timestamp::UNIX_EPOCH);
    leader.launch_id = Some("launch-leader".to_owned().into());
    let mut seat = crate::testkit::agent_state("codex", "helper", Timestamp::UNIX_EPOCH);
    seat.launch_id = Some("launch-helper".to_owned().into());
    let mut run = crate::store::run::RunRecord::new(
        crate::ids::WorkspaceId::from_project_root(checkout),
        leader.kind.clone(),
        crate::agents::PermissionMode::Auto,
        "lead".to_owned(),
        checkout.to_path_buf(),
    );
    run.launch_id = leader.launch_id.clone();
    let team = |launches: Vec<String>| {
        Record::sample(WorkflowRunId::new(), checkout).with_step(
            1,
            "crew",
            Work::Launch {
                launches,
                handle: None,
            },
        )
    };
    let seat_id = seat_launch(&seat);
    assert!(is_seat_launch(&seat_id));
    assert!(!is_seat_launch(run.run_id.as_str()));
    let record = team(vec![run.run_id.to_string(), seat_id]);
    let runs = [run];

    for (asking, waits) in [(false, None), (true, Some(1))] {
        seat.status = if asking {
            crate::agents::AgentStatus::Waiting
        } else {
            crate::agents::AgentStatus::Running
        };
        let agents = [leader.clone(), seat.clone()];
        assert_eq!(
            waits_on_user(&record, &StepAgents::new(&runs, &agents)),
            waits,
            "{asking}"
        );
    }

    seat.status = crate::agents::AgentStatus::Waiting;
    seat.ended_at = Some(Timestamp::UNIX_EPOCH);
    let ended_agents = [leader, seat];
    assert_eq!(
        waits_on_user(&record, &StepAgents::new(&runs, &ended_agents)),
        None,
        "ended seat must not count as asking"
    );
}

#[test]
fn an_open_raised_ask_counts_as_asking_for_waits_on_user_and_timeout_agent() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};

    let (_dir, state, _paths) = home();
    let checkout = Path::new("/repo");
    let t0 = Timestamp::from_second(1_700_000_000).unwrap();
    let opened = t0 + jiff::SignedDuration::from_secs(30);
    let ask = RaisedAsk {
        ask_id: crate::ids::AskId::new(),
        state: RaisedAskState::Open,
        raised_at: t0 + jiff::SignedDuration::from_secs(10),
        basis_at: t0 + jiff::SignedDuration::from_secs(10),
        opened_at: Some(opened),
        raised_by: None,
        text: Some("Ship now or wait?".to_owned()),
        brief: Some("Ship now?".to_owned()),
    };

    let mut leader = crate::testkit::agent_state("claude", "leader", t0);
    leader.launch_id = Some("launch-leader".to_owned().into());
    leader.name = Some("fixer".to_owned());
    leader.status = crate::agents::AgentStatus::Idle;
    leader.raised_ask = Some(ask.clone());
    let mut run = crate::store::run::RunRecord::new(
        crate::ids::WorkspaceId::from_project_root(checkout),
        leader.kind.clone(),
        crate::agents::PermissionMode::Auto,
        "fix".to_owned(),
        checkout.to_path_buf(),
    );
    run.launch_id = leader.launch_id.clone();
    let record = Record::sample(WorkflowRunId::new(), checkout).with_step(
        1,
        "fixer",
        Work::Launch {
            launches: vec![run.run_id.to_string()],
            handle: Some("@fixer".to_owned()),
        },
    );
    let runs = [run];

    let live = [leader.clone()];
    let step_agents = StepAgents::new(&runs, &live);
    assert!(
        step_agents.asking(runs[0].run_id.as_str()),
        "live resting agent with open raised ask must count as asking"
    );
    assert_eq!(waits_on_user(&record, &step_agents), Some(1));

    let classified = TimeoutAgent::from_agent(&state, Some(&leader));
    assert_eq!(classified.state, TimeoutAgentState::AskingUser);
    assert_eq!(classified.since, Some(opened));
    assert_eq!(classified.ask.as_deref(), Some("Ship now?"));

    let mut ended = leader;
    ended.ended_at = Some(opened + jiff::SignedDuration::from_secs(5));
    let ended_list = [ended];
    let ended_agents = StepAgents::new(&runs, &ended_list);
    assert!(
        !ended_agents.asking(runs[0].run_id.as_str()),
        "ended agent with raised_ask must not count as asking"
    );
    assert_eq!(waits_on_user(&record, &ended_agents), None);
}

#[test]
fn a_line_carrying_every_new_fact_decodes_in_an_older_binary() {
    #[allow(dead_code)]
    #[derive(Deserialize)]
    struct OldWireLine {
        number: u64,
        block: String,
        digest: String,
        #[serde(default)]
        phase: Option<String>,
        summary: String,
        at: Timestamp,
        #[serde(flatten)]
        outcome: OldWireOutcome,
    }

    #[allow(dead_code)]
    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum OldWireOutcome {
        Result(Value),
        ResultFile(PathBuf),
        Failure(Value),
    }

    #[allow(dead_code)]
    #[derive(Deserialize)]
    struct OldBounds {
        launches: u32,
        steps: u64,
        parallel: u32,
        #[serde(default)]
        expires: Option<Timestamp>,
    }

    #[allow(dead_code)]
    #[derive(Deserialize)]
    struct OldOpenStep {
        number: u64,
        #[serde(default)]
        parent: Option<u64>,
        block: String,
        object: Value,
        digest: String,
        #[serde(default)]
        phase: Option<String>,
        summary: String,
        opened: Timestamp,
        attempt: u32,
        #[serde(default)]
        expires: Option<Timestamp>,
        work: Work,
    }

    #[allow(dead_code)]
    #[derive(Deserialize)]
    struct OldRecord {
        version: u32,
        bounds: OldBounds,
        log: LogCursor,
        open: BTreeMap<u64, OldOpenStep>,
    }

    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let opened = Timestamp::from_second(100).unwrap();
    let settled_at = Timestamp::from_second(200).unwrap();
    let mut next_record = first.clone();
    next_record.bounds.timeout = Some("3h".to_owned());
    next_record.bounds.expires = Some(Timestamp::from_second(10_900).unwrap());
    next_record.open.insert(
        9,
        OpenStep {
            number: 9,
            parent: Some(1),
            block: "watch".to_owned(),
            object: json!({ "when": "pr=merged" }),
            digest: "dw".to_owned(),
            phase: Some("watch".to_owned()),
            summary: "pr=merged".to_owned(),
            opened,
            attempt: 0,
            expires: None,
            paused: None,
            work: Work::Watch,
            last_look: Some(WatchLook {
                at: settled_at,
                readings: BTreeMap::from([("pr".to_owned(), Some("open".to_owned()))]),
            }),
        },
    );

    let full_agent = AnswerLine {
        number: 2,
        parent: Some(1),
        block: "team".to_owned(),
        digest: "d2".to_owned(),
        phase: Some("build".to_owned()),
        summary: "spot".to_owned(),
        opened: Some(opened),
        at: settled_at,
        input: Some(json!({ "team": "spot", "prompt": "build" })),
        attempts: Some(2),
        agent: Some(StepAgent {
            handle: Some("@glad-hazel".to_owned()),
            provider: "claude".to_owned(),
            session: Some("sess-1".to_owned()),
            run: Some("run_1".to_owned()),
            transcript: Some("/tmp/t.jsonl".to_owned()),
        }),
        seats: vec![
            StepSeat {
                handle: Some("@glad-hazel".to_owned()),
                name: Some("glad-hazel".to_owned()),
                role: Some("coder".to_owned()),
                leader: true,
                provider: "claude".to_owned(),
                session: Some("sess-1".to_owned()),
                run: Some("run_1".to_owned()),
            },
            StepSeat {
                handle: Some("@steady-quill".to_owned()),
                name: Some("steady-quill".to_owned()),
                role: Some("reviewer".to_owned()),
                leader: false,
                provider: "codex".to_owned(),
                session: Some("sess-2".to_owned()),
                run: None,
            },
        ],
        board: Some("Build".to_owned()),
        at_timeout: Some(TimeoutSnapshot {
            agent: TimeoutAgent {
                handle: Some("@steady-quill".to_owned()),
                provider: Some("codex".to_owned()),
                state: TimeoutAgentState::AskingUser,
                since: Some(Timestamp::from_second(150).unwrap()),
                last_activity: Some(Timestamp::from_second(180).unwrap()),
                ask: Some("Merge now?".to_owned()),
            },
            children: vec![TimeoutChild {
                handle: Some("@simple-cable".to_owned()),
                kind: TimeoutChildKind::Subagent,
                profile: Some("gatekeeper".to_owned()),
                provider: "codex".to_owned(),
                session: Some("sess-child".to_owned()),
                run: Some("run_child".to_owned()),
                transcript: Some("/tmp/child.jsonl".to_owned()),
                started: Some(Timestamp::from_second(140).unwrap()),
                state: TimeoutAgentState::MidTurn,
                last_activity: Some(Timestamp::from_second(190).unwrap()),
                task: Some("Run the gate".to_owned()),
                stop: TimeoutChildStop::WithParent,
            }],
        }),
        last_look: Some(WatchLook {
            at: Timestamp::from_second(195).unwrap(),
            readings: BTreeMap::from([
                ("ci".to_owned(), Some("passed".to_owned())),
                ("pr".to_owned(), None),
            ]),
        }),
        dropped: vec![DroppedStep {
            number: 3,
            block: "agent".to_owned(),
            summary: "sweeper".to_owned(),
        }],
        launch_refused: false,
        settled: Settled::Failure(json!({
            "block": "team",
            "cause": "timeout",
            "reason": "the call ran past its timeout of 3h",
            "step": 2,
            "handle": "@glad-hazel"
        })),
    };
    let spilled_result_and_input = AnswerLine {
        number: 4,
        parent: None,
        block: "agent".to_owned(),
        digest: "d4".to_owned(),
        phase: Some("sweep".to_owned()),
        summary: "sweeper".to_owned(),
        opened: Some(opened),
        at: settled_at,
        input: Some(json!({ "prompt": "p".repeat(LINE_RESULT_CAP + 16) })),
        attempts: Some(1),
        agent: Some(StepAgent {
            handle: Some("@bold-pillar".to_owned()),
            provider: "antigravity".to_owned(),
            session: Some("sess-4".to_owned()),
            run: Some("run_4".to_owned()),
            transcript: None,
        }),
        seats: Vec::new(),
        board: None,
        at_timeout: None,
        last_look: None,
        dropped: Vec::new(),
        launch_refused: false,
        settled: Settled::Result(json!({ "report": "r".repeat(LINE_RESULT_CAP + 16) })),
    };
    let inline_result = AnswerLine {
        number: 5,
        parent: Some(1),
        opened: Some(opened),
        input: Some(json!({})),
        ..line(5, json!(12345))
    };

    let committed = commit(
        &paths,
        &first,
        next_record,
        &[
            full_agent.clone(),
            spilled_result_and_input.clone(),
            inline_result.clone(),
        ],
        &[line(1, json!({ "verdict": "approve" }))],
        &[],
        &guard,
    )
    .unwrap();

    let decoded = answers(&paths, &committed).unwrap();
    assert_eq!(
        decoded,
        [full_agent, spilled_result_and_input, inline_result]
    );
    let loaded = load(&paths).unwrap().unwrap();
    assert_eq!(loaded.bounds.timeout.as_deref(), Some("3h"));
    assert!(loaded.display_log > 0);
    assert!(loaded.open[&9].last_look.is_some());

    let raw_record = std::fs::read(&paths.record).unwrap();
    let old_record: OldRecord = serde_json::from_slice(&raw_record).unwrap();
    assert_eq!(old_record.version, VERSION);
    assert_eq!(old_record.bounds.launches, 50);
    assert_eq!(old_record.log.lines, 3);
    assert_eq!(old_record.open[&9].number, 9);

    let raw_answers = std::fs::read(paths.answers(1)).unwrap();
    let old_lines: Vec<OldWireLine> = raw_answers
        .split_inclusive(|b| *b == b'\n')
        .map(|raw| serde_json::from_slice(raw).unwrap())
        .collect();
    assert_eq!(old_lines.len(), 3);
    assert_eq!(old_lines[0].number, 2);
    assert_eq!(old_lines[0].block, "team");
    assert_eq!(old_lines[0].digest, "d2");
    assert_eq!(old_lines[0].phase.as_deref(), Some("build"));
    assert_eq!(old_lines[0].summary, "spot");
    assert_eq!(old_lines[0].at, settled_at);
    assert!(matches!(old_lines[0].outcome, OldWireOutcome::Failure(_)));
    assert!(matches!(
        old_lines[1].outcome,
        OldWireOutcome::ResultFile(_)
    ));
    assert!(matches!(old_lines[2].outcome, OldWireOutcome::Result(ref v) if *v == json!(12345)));
}

#[test]
fn a_large_input_spills_to_a_sidecar_and_a_missing_input_sidecar_never_blocks_answers() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let large_input = json!({ "prompt": "a".repeat(LINE_RESULT_CAP + 1) });
    let answer = AnswerLine {
        opened: Some(Timestamp::UNIX_EPOCH),
        input: Some(large_input.clone()),
        ..line(1, json!({ "ok": true }))
    };
    let next = commit(&paths, &first, first.clone(), &[answer], &[], &[], &guard).unwrap();
    assert!(
        next.log.length < 1024,
        "spilled input keeps the answer line compact ({} bytes)",
        next.log.length
    );
    let sidecar = paths.results().join("1.1.input.json");
    assert!(sidecar.exists(), "input sidecar written at {sidecar:?}");
    let read = answers(&paths, &next).unwrap();
    assert_eq!(read[0].input, Some(large_input));
    assert_eq!(read[0].settled, Settled::Result(json!({ "ok": true })));

    std::fs::remove_file(&sidecar).unwrap();
    let without_sidecar = answers(&paths, &next).unwrap();
    assert_eq!(without_sidecar[0].input, None);
    assert_eq!(
        without_sidecar[0].settled,
        Settled::Result(json!({ "ok": true }))
    );
}

#[test]
fn display_calls_round_trip_cut_torn_tails_and_tolerate_a_missing_file() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let call_one = AnswerLine {
        number: 1,
        block: "workflow".to_owned(),
        summary: "child".to_owned(),
        opened: Some(Timestamp::from_second(10).unwrap()),
        at: Timestamp::from_second(20).unwrap(),
        input: Some(json!({ "name": "child", "pad": "x".repeat(LINE_RESULT_CAP + 8) })),
        settled: Settled::Result(json!({ "out": "y".repeat(LINE_RESULT_CAP + 8) })),
        ..line(1, Value::Null)
    };
    let one = commit(
        &paths,
        &first,
        first.clone(),
        &[],
        std::slice::from_ref(&call_one),
        &[],
        &guard,
    )
    .unwrap();
    assert!(one.display_log > 0);
    assert_eq!(one.log.lines, 0, "display calls never enter answers");
    assert!(answers(&paths, &one).unwrap().is_empty());
    assert_eq!(
        display_calls(&paths, &one).unwrap(),
        std::slice::from_ref(&call_one)
    );

    crate::disk::atomic::append_record_bytes(&paths.calls(1), b"{\"torn\":").unwrap();
    assert_eq!(
        display_calls(&paths, &one).unwrap(),
        std::slice::from_ref(&call_one)
    );
    let call_two = AnswerLine {
        number: 4,
        block: "workflow".to_owned(),
        summary: "second".to_owned(),
        settled: Settled::Result(json!(42)),
        ..line(4, Value::Null)
    };
    let two = commit(
        &paths,
        &one,
        one.clone(),
        &[],
        std::slice::from_ref(&call_two),
        &[],
        &guard,
    )
    .unwrap();
    assert_eq!(display_calls(&paths, &two).unwrap(), [call_one, call_two]);

    std::fs::remove_file(paths.calls(1)).unwrap();
    assert!(display_calls(&paths, &two).unwrap().is_empty());
    let call_three = AnswerLine {
        number: 7,
        block: "workflow".to_owned(),
        summary: "third".to_owned(),
        settled: Settled::Result(json!("ok")),
        ..line(7, Value::Null)
    };
    let three = commit(
        &paths,
        &two,
        two.clone(),
        &[],
        std::slice::from_ref(&call_three),
        &[],
        &guard,
    )
    .unwrap();
    assert_eq!(display_calls(&paths, &three).unwrap(), [call_three]);
}

#[test]
fn write_log_and_remove_stale_manage_display_logs_and_input_sidecars() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let large_answer = AnswerLine {
        input: Some(json!({ "p": "a".repeat(LINE_RESULT_CAP + 4) })),
        ..line(2, json!({ "r": "b".repeat(LINE_RESULT_CAP + 4) }))
    };
    let large_call = AnswerLine {
        number: 1,
        block: "workflow".to_owned(),
        input: Some(json!({ "p": "c".repeat(LINE_RESULT_CAP + 4) })),
        settled: Settled::Result(json!({ "r": "d".repeat(LINE_RESULT_CAP + 4) })),
        ..line(1, Value::Null)
    };
    let one = commit(
        &paths,
        &first,
        first.clone(),
        std::slice::from_ref(&large_answer),
        std::slice::from_ref(&large_call),
        &[],
        &guard,
    )
    .unwrap();

    std::fs::write(paths.results().join("2.99.input.json"), "{}").unwrap();
    let (cursor, display_len) = write_log(
        &paths,
        2,
        std::slice::from_ref(&large_answer),
        std::slice::from_ref(&large_call),
        &guard,
    )
    .unwrap();
    assert!(!paths.results().join("2.99.input.json").exists());
    assert!(display_len > 0);

    let mut next = one.clone();
    next.log = cursor;
    next.display_log = display_len;
    let two = commit(&paths, &one, next, &[], &[], &[], &guard).unwrap();
    assert_eq!(answers(&paths, &two).unwrap(), [large_answer]);
    assert_eq!(display_calls(&paths, &two).unwrap(), [large_call]);

    remove_stale(&paths, &two, &guard).unwrap();
    assert!(!paths.answers(1).exists());
    assert!(!paths.calls(1).exists());
    assert!(!paths.results().join("1.2.input.json").exists());
    assert!(!paths.results().join("1.1.call.input.json").exists());
    assert!(paths.answers(2).exists());
    assert!(paths.calls(2).exists());
    assert!(paths.results().join("2.2.input.json").exists());
    assert!(paths.results().join("2.1.call.input.json").exists());
}

#[test]
fn steps_merges_answers_display_calls_and_open_steps_in_number_order() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let call_1 = AnswerLine {
        number: 1,
        block: "workflow".to_owned(),
        summary: "child".to_owned(),
        settled: Settled::Result(json!("done")),
        ..line(1, Value::Null)
    };
    let ans_2 = AnswerLine {
        number: 2,
        parent: Some(1),
        ..line(2, json!(2))
    };
    let ans_4 = AnswerLine {
        number: 4,
        ..line(4, json!(4))
    };
    let mut with_open = first.clone();
    with_open = with_open.with_step(3, "running", Work::Due);
    let committed = commit(
        &paths,
        &first,
        with_open,
        &[ans_4.clone(), ans_2.clone()],
        std::slice::from_ref(&call_1),
        &[],
        &guard,
    )
    .unwrap();

    let merged = steps(&paths, &committed).unwrap();
    let numbers: Vec<(u64, &str)> = merged
        .iter()
        .map(|step| match step {
            Step::Answered(l) => (l.number, "answered"),
            Step::Called(l) => (l.number, "called"),
            Step::Open(o) => (o.number, "open"),
        })
        .collect();
    assert_eq!(
        numbers,
        [(1, "called"), (2, "answered"), (3, "open"), (4, "answered"),]
    );
    assert_eq!(merged[0], Step::Called(call_1));
    assert_eq!(merged[1], Step::Answered(ans_2));
    assert_eq!(merged[3], Step::Answered(ans_4));

    std::fs::remove_file(paths.calls(1)).unwrap();
    let without_calls = steps(&paths, &committed).unwrap();
    let numbers: Vec<u64> = without_calls.iter().map(Step::number).collect();
    assert_eq!(numbers, [2, 3, 4]);
}

#[test]
fn step_attempts_counts_starts_in_current_generation_and_none_for_non_starting_blocks() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(first_attempt(0), 0);
    assert_eq!(first_attempt(1), 0);
    assert_eq!(first_attempt(2), STARTS);
    assert_eq!(first_attempt(3), 2 * STARTS);
    let mut record = Record::sample(WorkflowRunId::new(), dir.path());
    record.files = 2;

    let make_open = |block: &str, attempt: u32| OpenStep {
        number: 1,
        parent: None,
        block: block.to_owned(),
        object: json!({}),
        digest: "d".to_owned(),
        phase: None,
        summary: String::new(),
        opened: Timestamp::UNIX_EPOCH,
        attempt,
        expires: None,
        paused: None,
        work: Work::Due,
        last_look: None,
    };

    assert_eq!(record.step_attempts(&make_open("watch", 3)), None);
    assert_eq!(record.step_attempts(&make_open("sleep", 3)), None);
    assert_eq!(record.step_attempts(&make_open("workflow", 3)), None);
    assert_eq!(record.step_attempts(&make_open("schedule", 3)), None);
    assert_eq!(record.step_attempts(&make_open("now", 3)), None);
    assert_eq!(record.step_attempts(&make_open("agent", 3)), Some(0));
    assert_eq!(record.step_attempts(&make_open("agent", 4)), Some(1));
    assert_eq!(record.step_attempts(&make_open("team", 5)), Some(2));
    assert_eq!(record.step_attempts(&make_open("shell", 4)), Some(1));
}

#[test]
fn timeout_agent_from_agent_classifies_waiting_mid_turn_at_rest_and_unknown_states() {
    use crate::agents::{
        AgentContext, AgentState, AgentStatus, AskKind, BudgetPark, BudgetScope, BudgetWindow,
        OpenAsk, TurnPhase, TurnSettle, TurnSettleOutcome,
    };
    use crate::ids::AgentSessionId;

    let (_dir, state, _paths) = home();
    let t0 = Timestamp::from_second(1_700_000_000).unwrap();
    let ts = |s: i64| t0 + jiff::SignedDuration::from_secs(s);

    let none = TimeoutAgent::from_agent(&state, None);
    assert_eq!(none.state, TimeoutAgentState::Unknown);
    assert_eq!(none.handle, None);
    assert_eq!(none.provider, None);
    assert_eq!(none.last_activity, None);

    let mut prov = AgentState::stub("claude", "launch_prov_1", AgentStatus::Idle);
    prov.name = Some("prov-agent".to_owned());
    prov.last_activity = ts(10);
    let got_prov = TimeoutAgent::from_agent(&state, Some(&prov));
    assert_eq!(got_prov.state, TimeoutAgentState::Unknown);
    assert_eq!(got_prov.handle, None);
    assert_eq!(got_prov.provider, None);

    let mut waiting = AgentState::stub("codex", "sess-wait", AgentStatus::Waiting);
    waiting.name = Some("steady-quill".to_owned());
    waiting.last_activity = ts(20);
    waiting.open_ask = Some(OpenAsk {
        id: crate::ids::AskId::new(),
        native_key: None,
        kind: AskKind::Question,
        since: ts(18),
        extra_questions: 0,
        detail: Some("Proceed?".to_owned()),
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    });
    let got_wait = TimeoutAgent::from_agent(&state, Some(&waiting));
    assert_eq!(got_wait.handle.as_deref(), Some("@steady-quill"));
    assert_eq!(got_wait.provider.as_deref(), Some("codex"));
    assert_eq!(got_wait.state, TimeoutAgentState::AskingUser);
    assert_eq!(got_wait.since, Some(ts(18)));
    assert_eq!(got_wait.last_activity, Some(ts(20)));
    assert_eq!(got_wait.ask.as_deref(), Some("Proceed?"));

    let mut mid = AgentState::stub("claude", "sess-mid", AgentStatus::Running);
    mid.name = Some("mid-oak".to_owned());
    mid.turn_started_at = Some(ts(30));
    mid.last_activity = ts(35);
    let got_mid = TimeoutAgent::from_agent(&state, Some(&mid));
    assert_eq!(got_mid.handle.as_deref(), Some("@mid-oak"));
    assert_eq!(got_mid.provider.as_deref(), Some("claude"));
    assert_eq!(got_mid.state, TimeoutAgentState::MidTurn);
    assert_eq!(got_mid.since, Some(ts(30)));
    assert_eq!(got_mid.last_activity, Some(ts(35)));

    let mut rest = AgentState::stub("claude", "sess-rest", AgentStatus::Idle);
    rest.name = Some("glad-hazel".to_owned());
    rest.turn_ended_at = Some(ts(40));
    rest.last_activity = ts(45);
    let mut ctx = AgentContext::new("claude", ts(45));
    ctx.settle = Some(TurnSettle {
        at: ts(42),
        outcome: TurnSettleOutcome::Complete,
    });
    rest.context = Some(ctx);
    let got_rest = TimeoutAgent::from_agent(&state, Some(&rest));
    assert_eq!(got_rest.handle.as_deref(), Some("@glad-hazel"));
    assert_eq!(got_rest.provider.as_deref(), Some("claude"));
    assert_eq!(got_rest.state, TimeoutAgentState::AtRest);
    assert_eq!(got_rest.since, Some(ts(42)));
    assert_eq!(got_rest.last_activity, Some(ts(45)));

    let mut paused = AgentState::stub("claude", "sess-paused", AgentStatus::Paused);
    paused.turn_ended_at = Some(ts(50));
    paused.last_activity = ts(55);
    assert_eq!(
        TimeoutAgent::from_agent(&state, Some(&paused)).state,
        TimeoutAgentState::Unknown
    );

    let mut sleeping = AgentState::stub("claude", "sess-sleep", AgentStatus::Sleeping);
    sleeping.turn_ended_at = Some(ts(50));
    sleeping.last_activity = ts(55);
    assert_eq!(
        TimeoutAgent::from_agent(&state, Some(&sleeping)).state,
        TimeoutAgentState::Unknown
    );

    let mut parked = AgentState::stub("claude", "sess-park", AgentStatus::Running);
    parked.phase = TurnPhase::Parked;
    parked.turn_started_at = Some(ts(50));
    parked.last_activity = ts(55);
    assert_eq!(
        TimeoutAgent::from_agent(&state, Some(&parked)).state,
        TimeoutAgentState::Unknown
    );

    let mut budget = AgentState::stub("claude", "sess-budget", AgentStatus::Idle);
    budget.turn_ended_at = Some(ts(50));
    budget.budget_park = Some(BudgetPark {
        cap_usd: 10.0,
        spend_usd: 10.5,
        window: BudgetWindow::Session,
        at: ts(52),
        scope: BudgetScope::Agent,
        account_kind: None,
        resets_at: Some(ts(90)),
        reset_window: None,
    });
    assert_eq!(
        TimeoutAgent::from_agent(&state, Some(&budget)).state,
        TimeoutAgentState::Unknown
    );

    let mut never_started = AgentState::stub("claude", "sess-fresh", AgentStatus::Idle);
    never_started.registered_at = Some(ts(60));
    never_started.last_activity = ts(60);
    assert_eq!(
        TimeoutAgent::from_agent(&state, Some(&never_started)).state,
        TimeoutAgentState::Unknown
    );

    let mut unknown_provider = AgentState::stub("custom-no-lifecycle", "sess-u", AgentStatus::Idle);
    unknown_provider.agent_id = AgentSessionId::from("sess-u");
    unknown_provider.turn_ended_at = Some(ts(70));
    unknown_provider.last_activity = ts(70);
    assert_eq!(
        TimeoutAgent::from_agent(&state, Some(&unknown_provider)).state,
        TimeoutAgentState::Unknown
    );
}

#[test]
fn parent_run_round_trips_and_decodes_older_or_newer_records() {
    let parent = WorkflowRunId::new();
    let mut nested = record(WorkflowRunId::new());
    nested.parent_run = Some(parent.clone());
    nested.depth = 1;
    let mut raw = serde_json::to_value(&nested).unwrap();
    assert_eq!(raw["parent_run"], json!(parent.as_str()));

    raw["future_field"] = json!("ignored");
    let decoded: Record = serde_json::from_value(raw).unwrap();
    assert_eq!(decoded, nested);

    let top = record(WorkflowRunId::new());
    let top_json = serde_json::to_value(&top).unwrap();
    assert!(top_json.get("parent_run").is_none(), "{top_json:#}");
    let decoded_top: Record = serde_json::from_value(top_json).unwrap();
    assert_eq!(decoded_top.parent_run, None);
}

#[test]
fn a_record_with_an_open_sleep_step_round_trips_and_words_its_wake_time() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let until: Timestamp = "2026-11-30T15:30:00Z".parse().unwrap();
    let mut next = first.clone().with_step(1, "15m", Work::Sleep { until });
    next.open.get_mut(&1).unwrap().block = "sleep".to_owned();
    next.open.get_mut(&1).unwrap().object = json!({ "for": "15m" });
    commit(&paths, &first, next.clone(), &[], &[], &[], &guard).unwrap();

    let raw: Value = serde_json::from_slice(&std::fs::read(&paths.record).unwrap()).unwrap();
    assert_eq!(
        raw["open"]["1"]["work"],
        json!({ "kind": "sleep", "until": until })
    );
    assert!(raw["open"]["1"].get("expires").is_none());

    let loaded = load(&paths).unwrap().unwrap();
    assert_eq!(loaded, next);
    assert_eq!(
        loaded.open[&1].work.waits_on(),
        format!(
            "sleep until {}",
            crate::utils::time::format_local_timestamp(until)
        )
    );
}

#[test]
fn step_base_joins_enclosing_workflow_cwds_and_place_joins_the_steps_own() {
    let checkout = PathBuf::from("/repo");
    let mut rec = Record::sample(WorkflowRunId::new(), &checkout);
    let step =
        |number: u64, parent: Option<u64>, block: &str, object: Value, work: Work| OpenStep {
            number,
            parent,
            block: block.to_owned(),
            object,
            digest: String::new(),
            phase: None,
            summary: String::new(),
            opened: Timestamp::UNIX_EPOCH,
            attempt: 0,
            expires: None,
            paused: None,
            work,
            last_look: None,
        };
    let wf = |number: u64, parent: Option<u64>, cwd: Option<&str>| {
        let mut obj = json!({ "name": "child" });
        if let Some(cwd) = cwd {
            obj["cwd"] = json!(cwd);
        }
        step(
            number,
            parent,
            "workflow",
            obj,
            Work::Workflow {
                give_up: None,
                skip_capacity: None,
            },
        )
    };
    let root_plain = step(1, None, "shell", json!({ "command": "pwd" }), Work::Due);
    let root_sub = step(
        2,
        None,
        "shell",
        json!({ "command": "pwd", "cwd": "sub" }),
        Work::Due,
    );
    rec.open.insert(3, wf(3, None, Some("a")));
    rec.open.insert(4, wf(4, Some(3), None));
    rec.open.insert(5, wf(5, Some(4), Some("b")));
    let nested_plain = step(6, Some(5), "shell", json!({ "command": "pwd" }), Work::Due);
    let nested_rel = step(
        7,
        Some(5),
        "shell",
        json!({ "command": "pwd", "cwd": "c" }),
        Work::Due,
    );
    let nested_abs = step(
        8,
        Some(5),
        "shell",
        json!({ "command": "pwd", "cwd": "/own" }),
        Work::Due,
    );
    rec.open.insert(9, wf(9, Some(5), Some("/abs/place")));
    rec.open.insert(10, wf(10, Some(9), Some("leaf")));
    let replaced_plain = step(
        11,
        Some(10),
        "watch",
        json!({ "when": "ci=passed" }),
        Work::Watch,
    );
    let replaced_rel = step(
        12,
        Some(10),
        "watch",
        json!({ "when": "ci=passed", "cwd": "inner" }),
        Work::Watch,
    );

    assert_eq!(rec.base(&root_plain), PathBuf::from("/repo"));
    assert_eq!(rec.place(&root_plain), PathBuf::from("/repo"));
    assert_eq!(rec.base(&root_sub), PathBuf::from("/repo"));
    assert_eq!(rec.place(&root_sub), PathBuf::from("/repo/sub"));

    assert_eq!(rec.base(&nested_plain), PathBuf::from("/repo/a/b"));
    assert_eq!(rec.place(&nested_plain), PathBuf::from("/repo/a/b"));
    assert_eq!(rec.base(&nested_rel), PathBuf::from("/repo/a/b"));
    assert_eq!(rec.place(&nested_rel), PathBuf::from("/repo/a/b/c"));
    assert_eq!(rec.base(&nested_abs), PathBuf::from("/repo/a/b"));
    assert_eq!(rec.place(&nested_abs), PathBuf::from("/own"));

    assert_eq!(rec.base(&replaced_plain), PathBuf::from("/abs/place/leaf"));
    assert_eq!(rec.place(&replaced_plain), PathBuf::from("/abs/place/leaf"));
    assert_eq!(rec.base(&replaced_rel), PathBuf::from("/abs/place/leaf"));
    assert_eq!(
        rec.place(&replaced_rel),
        PathBuf::from("/abs/place/leaf/inner")
    );
}

#[test]
fn a_record_with_paused_timers_round_trips_and_one_without_them_decodes() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let expires: Timestamp = "2026-11-30T15:30:00Z".parse().unwrap();
    let since: Timestamp = "2026-11-30T15:05:00Z".parse().unwrap();
    let mark = Paused { since, step: 1 };
    let mut paused = first.clone().with_step(
        1,
        "review",
        Work::Launch {
            launches: vec!["L1".to_owned()],
            handle: Some("@rev".to_owned()),
        },
    );
    paused.bounds.expires = Some(expires);
    paused.bounds.paused = Some(mark);
    let step = paused.open.get_mut(&1).unwrap();
    step.expires = Some(expires);
    step.paused = Some(mark);
    commit(&paths, &first, paused.clone(), &[], &[], &[], &guard).unwrap();

    let raw: Value = serde_json::from_slice(&std::fs::read(&paths.record).unwrap()).unwrap();
    assert_eq!(
        raw["bounds"]["paused"],
        json!({ "since": since, "step": 1 })
    );
    assert_eq!(
        raw["open"]["1"]["paused"],
        json!({ "since": since, "step": 1 })
    );
    assert_eq!(load(&paths).unwrap().unwrap(), paused);

    let mut active = paused.clone();
    active.bounds.paused = None;
    active.open.get_mut(&1).unwrap().paused = None;
    commit(&paths, &paused, active.clone(), &[], &[], &[], &guard).unwrap();
    let raw: Value = serde_json::from_slice(&std::fs::read(&paths.record).unwrap()).unwrap();
    assert!(raw["bounds"].get("paused").is_none(), "{raw:#}");
    assert!(raw["open"]["1"].get("paused").is_none(), "{raw:#}");

    let decoded: Record = serde_json::from_value(raw).unwrap();
    assert_eq!(decoded, active);
    assert_eq!(decoded.bounds.paused, None);
    assert_eq!(decoded.open[&1].paused, None);
}

#[test]
fn steps_lets_an_open_step_win_over_a_stale_display_row_of_the_same_number() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let stale_call = AnswerLine {
        number: 1,
        block: "workflow".to_owned(),
        summary: "child".to_owned(),
        settled: Settled::Failure(json!({
            "block": "workflow",
            "reason": "old child failure",
            "step": 1,
        })),
        ..line(1, Value::Null)
    };
    let with_open = first.clone().with_step(
        1,
        "child",
        Work::Workflow {
            give_up: None,
            skip_capacity: None,
        },
    );
    let committed = commit(
        &paths,
        &first,
        with_open,
        &[],
        std::slice::from_ref(&stale_call),
        &[],
        &guard,
    )
    .unwrap();

    let merged = steps(&paths, &committed).unwrap();
    assert!(
        matches!(merged.as_slice(), [Step::Open(step)] if step.number == 1),
        "open step must win over stale display row of the same number: {merged:#?}"
    );
}

#[test]
fn display_calls_and_steps_skip_malformed_lines_while_reading_good_lines() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let call_1 = AnswerLine {
        number: 1,
        block: "workflow".to_owned(),
        summary: "first".to_owned(),
        settled: Settled::Result(json!("one")),
        ..line(1, Value::Null)
    };
    let call_2 = AnswerLine {
        number: 2,
        block: "workflow".to_owned(),
        summary: "second".to_owned(),
        settled: Settled::Result(json!("two")),
        ..line(2, Value::Null)
    };
    let mut committed = commit(
        &paths,
        &first,
        first.clone(),
        &[],
        &[call_1.clone(), call_2.clone()],
        &[],
        &guard,
    )
    .unwrap();
    let calls_path = paths.calls(1);
    let encoded = std::fs::read(&calls_path).unwrap();
    let mut lines_iter = encoded.split_inclusive(|b| *b == b'\n');
    let first_line = lines_iter.next().unwrap();
    let second_line = lines_iter.next().unwrap();
    let mut corrupted = Vec::new();
    corrupted.extend_from_slice(first_line);
    corrupted.extend_from_slice(b"{not-valid-json\n");
    corrupted.extend_from_slice(second_line);
    std::fs::write(&calls_path, &corrupted).unwrap();
    committed.display_log = corrupted.len() as u64;

    assert_eq!(
        display_calls(&paths, &committed).unwrap(),
        [call_1.clone(), call_2.clone()]
    );
    assert_eq!(
        steps(&paths, &committed).unwrap(),
        [Step::Called(call_1), Step::Called(call_2)]
    );
}

#[test]
fn step_agents_prefers_live_holder_after_swap_for_supervised_run_and_team_seat() {
    use crate::agents::state::{AgentState, AgentStatus, RaisedAsk, RaisedAskState};
    use crate::ids::{AgentKind, AgentSessionId, AskId};
    use crate::store::run::RunRecord;

    let ts = |s: i64| Timestamp::from_second(s).unwrap();
    let launch_id = AgentSessionId::from("launch-swap");

    let mut run = RunRecord::new(
        crate::ids::WorkspaceId::from_project_root(Path::new("/repo")),
        AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        "task".to_owned(),
        PathBuf::from("/repo"),
    );
    run.launch_id = Some(launch_id.clone());

    let make_ask = || RaisedAsk {
        ask_id: AskId::new(),
        state: RaisedAskState::Open,
        raised_at: ts(50),
        basis_at: ts(50),
        opened_at: Some(ts(50)),
        raised_by: None,
        text: Some("Continue?".to_owned()),
        brief: None,
    };

    let mut old_row = AgentState::stub("claude", "sess-old", AgentStatus::Idle);
    old_row.launch_id = Some(launch_id.clone());
    old_row.ended_at = Some(ts(20));

    let mut new_row = AgentState::stub("claude", "sess-new", AgentStatus::Idle);
    new_row.launch_id = Some(launch_id.clone());
    new_row.raised_ask = Some(make_ask());

    let rows = vec![old_row.clone(), new_row.clone()];
    let runs = vec![run.clone()];
    let step_agents = StepAgents::new(&runs, &rows);
    assert_eq!(
        step_agents
            .agent(run.run_id.as_str())
            .map(|a| a.agent_id.as_str()),
        Some("sess-new"),
        "StepAgents::agent must select live successor over ended predecessor"
    );
    assert!(step_agents.asking(run.run_id.as_str()));
    let wf = Record::sample(WorkflowRunId::new(), Path::new("/repo")).with_step(
        1,
        "worker",
        Work::Launch {
            launches: vec![run.run_id.to_string()],
            handle: Some("@worker".to_owned()),
        },
    );
    assert_eq!(waits_on_user(&wf, &step_agents), Some(1));

    let mut prior_epoch = AgentState::stub("claude", "sess-e0", AgentStatus::Idle);
    prior_epoch.launch_id = Some(launch_id.clone());
    prior_epoch.epoch = 0;

    let mut next_epoch = AgentState::stub("codex", "sess-e1", AgentStatus::Waiting);
    next_epoch.launch_id = Some(launch_id.clone());
    next_epoch.epoch = 1;

    let epoch_rows = vec![prior_epoch, next_epoch];
    let epoch_agents = StepAgents::new(&runs, &epoch_rows);
    assert_eq!(
        epoch_agents
            .agent(run.run_id.as_str())
            .map(|a| a.agent_id.as_str()),
        Some("sess-e1"),
        "StepAgents::agent must select higher-epoch launch holder"
    );
    assert!(epoch_agents.asking(run.run_id.as_str()));
    assert_eq!(waits_on_user(&wf, &epoch_agents), Some(1));

    let seat_id = seat_launch(&old_row);
    assert_eq!(seat_id, seat_launch(&new_row));
    assert_eq!(
        step_agents.agent(&seat_id).map(|a| a.agent_id.as_str()),
        Some("sess-new"),
        "StepAgents::agent must select live team seat holder over ended predecessor"
    );
    assert!(step_agents.asking(&seat_id));
    let team_wf = Record::sample(WorkflowRunId::new(), Path::new("/repo")).with_step(
        2,
        "team",
        Work::Launch {
            launches: vec![seat_id],
            handle: Some("@team".to_owned()),
        },
    );
    assert_eq!(waits_on_user(&team_wf, &step_agents), Some(2));
}

#[test]
fn timeout_agent_turn_lifecycle_pins_every_builtin_and_unknown_kind() {
    use crate::agents::{AgentState, AgentStatus};

    let (_dir, state, _paths) = home();
    let t0 = Timestamp::from_second(1_700_000_000).unwrap();
    let ts = |s: i64| t0 + jiff::SignedDuration::from_secs(s);

    let builtins: Vec<_> = crate::agents::all_definitions().collect();
    assert_eq!(builtins.len(), 18);

    let mut non_mid_turn = Vec::new();
    for definition in builtins {
        let kind = definition.spec().kind;
        let mut row = AgentState::stub(kind, "sess-mid", AgentStatus::Running);
        row.turn_started_at = Some(ts(30));
        row.last_activity = ts(35);
        let outcome = TimeoutAgent::from_agent(&state, Some(&row)).state;
        if outcome != TimeoutAgentState::MidTurn {
            non_mid_turn.push((kind, outcome));
        }
    }
    non_mid_turn.sort_unstable_by_key(|(kind, _)| *kind);
    assert_eq!(non_mid_turn, []);

    let mut unknown = AgentState::stub("unregistered-plugin", "sess-mid", AgentStatus::Running);
    unknown.turn_started_at = Some(ts(30));
    unknown.last_activity = ts(35);
    assert_eq!(
        TimeoutAgent::from_agent(&state, Some(&unknown)).state,
        TimeoutAgentState::Unknown
    );

    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    for (kind, expected) in [
        ("testbot", TimeoutAgentState::MidTurn),
        ("minimalbot", TimeoutAgentState::Unknown),
    ] {
        let mut row = AgentState::stub(kind, "sess-mid", AgentStatus::Running);
        row.turn_started_at = Some(ts(30));
        row.last_activity = ts(35);
        assert_eq!(
            TimeoutAgent::from_agent(&state, Some(&row)).state,
            expected,
            "plugin {kind}"
        );
    }
}

fn set_mtime(path: &Path, modified: std::time::SystemTime) {
    std::fs::File::open(path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
}

#[test]
fn workflow_listing_aged_directory_skips_enumeration_and_reuses_records() {
    let (_dir, state, paths) = home();
    let (_first, _guard) = created(&state, &paths);
    set_mtime(
        &state.workflow_runs_dir(),
        std::time::SystemTime::UNIX_EPOCH,
    );
    let cold = listing(&state).unwrap();
    let reads_before = testkit::record_reads();
    let counts_before = super::super::sidecar::testkit::read_counts();
    let warm = listing(&state).unwrap();
    let counts_after = super::super::sidecar::testkit::read_counts();
    assert_eq!(testkit::record_reads() - reads_before, 0);
    assert_eq!(counts_after.0 - counts_before.0, 1);
    assert_eq!(counts_after.1 - counts_before.1, 0);
    assert_eq!(counts_after.2 - counts_before.2, 0);
    assert!(Arc::ptr_eq(&cold, &warm));
}

#[test]
fn workflow_listing_reuses_unchanged_records_per_directory() {
    let (_first_dir, first_state, first_paths) = home();
    let (_second_dir, second_state, _second_paths) = home();
    let (_first, _guard) = created(&first_state, &first_paths);
    let cold = listing(&first_state).unwrap();
    assert!(listing(&second_state).unwrap().is_empty());
    let reads_before = testkit::record_reads();
    let warm = listing(&first_state).unwrap();
    assert_eq!(testkit::record_reads() - reads_before, 0);
    assert!(Arc::ptr_eq(&cold, &warm));
}

#[test]
fn workflow_listing_sees_commit_after_aged_reuse_and_inside_same_tick() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let runs_dir = state.workflow_runs_dir();
    set_mtime(&runs_dir, std::time::SystemTime::UNIX_EPOCH);
    let cold = listing(&state).unwrap();
    assert!(Arc::ptr_eq(&listing(&state).unwrap(), &cold));
    let dir_stamp_before = FileStamp::from_metadata(&std::fs::metadata(&runs_dir).unwrap());
    let mut updated = first.clone();
    updated.covered = Some(1);
    let committed = commit(&paths, &first, updated, &[], &[], &[], &guard).unwrap();
    assert_eq!(
        FileStamp::from_metadata(&std::fs::metadata(&runs_dir).unwrap()),
        dir_stamp_before
    );
    let reads_before = testkit::record_reads();
    let after_aged = listing(&state).unwrap();
    assert_eq!(testkit::record_reads() - reads_before, 1);
    assert!(!Arc::ptr_eq(&after_aged, &cold));
    assert_eq!(after_aged[0].covered, Some(1));

    let same_tick = std::time::SystemTime::now();
    set_mtime(&runs_dir, same_tick);
    let before_same_tick = listing(&state).unwrap();
    let mut again = committed.clone();
    again.covered = Some(2);
    commit(&paths, &committed, again, &[], &[], &[], &guard).unwrap();
    set_mtime(&runs_dir, same_tick);
    let after_same_tick = listing(&state).unwrap();
    assert!(!Arc::ptr_eq(&after_same_tick, &before_same_tick));
    assert_eq!(after_same_tick[0].covered, Some(2));
}

#[test]
fn workflow_listing_detects_equal_length_and_timestamp_replacement() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let cold = listing(&state).unwrap();
    let held = std::fs::File::open(&paths.record).unwrap();
    let old_meta = held.metadata().unwrap();
    let mut next = first.clone();
    next.origin = Origin::Script("return 2".to_owned());
    commit(&paths, &first, next, &[], &[], &[], &guard).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&paths.record)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old_meta.modified().unwrap()))
        .unwrap();
    assert_eq!(
        std::fs::metadata(&paths.record).unwrap().len(),
        old_meta.len()
    );
    let changed = listing(&state).unwrap();
    drop(held);
    assert!(!Arc::ptr_eq(&changed, &cold));
    assert_eq!(changed[0].origin, Origin::Script("return 2".to_owned()));
}

#[test]
fn workflow_listing_tracks_creates_removals_and_ignores_staging_and_non_ids() {
    let (_dir, state, first_paths) = home();
    let (first, guard) = created(&state, &first_paths);
    let runs_dir = state.workflow_runs_dir();
    let cold = listing(&state).unwrap();
    assert_eq!(cold.len(), 1);

    std::fs::create_dir_all(runs_dir.join(".wfr_stage.staging")).unwrap();
    std::fs::create_dir_all(runs_dir.join("not-a-run-id")).unwrap();
    std::fs::write(runs_dir.join("stray.json"), "{").unwrap();
    let reads_before = testkit::record_reads();
    let with_noise = listing(&state).unwrap();
    assert_eq!(testkit::record_reads() - reads_before, 0);
    assert!(Arc::ptr_eq(&with_noise, &cold));
    assert_eq!(with_noise.len(), 1);

    let second_id = WorkflowRunId::new();
    let second_paths = state.workflow_run(&second_id);
    let staged = second_paths.home.with_extension("staged");
    std::fs::create_dir_all(&staged).unwrap();
    let mut second = record(second_id.clone());
    second.created_at = first.created_at + jiff::SignedDuration::from_secs(10);
    create(&staged, &second_paths, &second, &guard).unwrap();
    let reads_before = testkit::record_reads();
    let two = listing(&state).unwrap();
    assert_eq!(testkit::record_reads() - reads_before, 1);
    assert!(!Arc::ptr_eq(&two, &cold));
    assert_eq!(
        two.iter().map(|run| &run.id).collect::<Vec<_>>(),
        vec![&second_id, &first.id]
    );

    std::fs::remove_dir_all(&first_paths.home).unwrap();
    let reads_before = testkit::record_reads();
    let one = listing(&state).unwrap();
    assert_eq!(testkit::record_reads() - reads_before, 0);
    assert!(!Arc::ptr_eq(&one, &two));
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].id, second_id);
}

#[test]
fn workflow_listing_drops_unreadable_records_recovers_and_never_caches_strict_failures() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let resolved =
        crate::workspace::WorkspaceResolver::resolve_under(&project, None, dir.path()).unwrap();
    let state =
        crate::disk::paths::StatePaths::for_project_root_under(&project, dir.path()).unwrap();
    let runtime = crate::disk::paths::RuntimePaths::for_state_under(&state, &dir.path().join("rt"));
    let store = crate::Store::open(state.clone(), runtime).unwrap();
    store.record_workspace(&resolved).unwrap();

    let first_paths = state.workflow_run(&WorkflowRunId::new());
    let (first, guard) = created(&state, &first_paths);
    let second_id = WorkflowRunId::new();
    let second_paths = state.workflow_run(&second_id);
    let staged = second_paths.home.with_extension("staged");
    std::fs::create_dir_all(&staged).unwrap();
    let second = record(second_id.clone());
    create(&staged, &second_paths, &second, &guard).unwrap();

    set_mtime(
        &state.workflow_runs_dir(),
        std::time::SystemTime::UNIX_EPOCH,
    );
    let initial = listing(&state).unwrap();
    assert_eq!(initial.len(), 2);

    crate::disk::atomic::write_bytes_atomically(&first_paths.record, b"{\"version\":99}").unwrap();
    let reads_before_bad_version = testkit::record_reads();
    let bad_version = listing(&state).unwrap();
    assert_eq!(testkit::record_reads() - reads_before_bad_version, 1);
    assert!(!Arc::ptr_eq(&bad_version, &initial));
    assert_eq!(bad_version.len(), 1);
    assert_eq!(bad_version[0].id, second_id);

    let reads_before_bad_version_warm = testkit::record_reads();
    let bad_version_warm = listing(&state).unwrap();
    assert_eq!(testkit::record_reads() - reads_before_bad_version_warm, 0);
    assert!(Arc::ptr_eq(&bad_version_warm, &bad_version));

    assert!(matches!(
        unended_under(dir.path(), true),
        Err(WorkflowRunStoreErr::Version { version: 99, .. })
    ));
    assert!(matches!(
        unended_under(dir.path(), true),
        Err(WorkflowRunStoreErr::Version { version: 99, .. })
    ));

    crate::disk::atomic::write_bytes_atomically(&first_paths.record, b"{corrupt").unwrap();
    let reads_before_corrupt = testkit::record_reads();
    let corrupt = listing(&state).unwrap();
    assert_eq!(testkit::record_reads() - reads_before_corrupt, 1);
    assert_eq!(corrupt.len(), 1);
    assert_eq!(corrupt[0].id, second_id);

    let reads_before_corrupt_warm = testkit::record_reads();
    let corrupt_warm = listing(&state).unwrap();
    assert_eq!(testkit::record_reads() - reads_before_corrupt_warm, 0);
    assert!(Arc::ptr_eq(&corrupt_warm, &corrupt));

    assert!(matches!(
        unended_under(dir.path(), true),
        Err(WorkflowRunStoreErr::Json { .. })
    ));

    let restored = commit(&first_paths, &first, first.clone(), &[], &[], &[], &guard).unwrap();
    let reads_before_recovered = testkit::record_reads();
    let recovered = listing(&state).unwrap();
    assert_eq!(testkit::record_reads() - reads_before_recovered, 1);
    assert_eq!(recovered.len(), 2);
    assert!(recovered.iter().any(|run| run.id == restored.id));
    assert_eq!(unended_under(dir.path(), true).unwrap().len(), 2);
}

#[test]
fn hold_key_and_launch_refused_round_trip_and_decode_legacy_records() {
    let legacy_hold: Hold =
        serde_json::from_value(json!({ "by": "room", "reason": "5h headroom short" })).unwrap();
    assert_eq!(
        legacy_hold,
        Hold::Room {
            reason: "5h headroom short".to_owned(),
            kind: None,
            key: None,
        }
    );
    let legacy_hold_json = serde_json::to_value(&legacy_hold).unwrap();
    assert!(legacy_hold_json.get("key").is_none(), "{legacy_hold_json}");

    let mw_hold = Hold::Room {
        reason: "middleware gate.js held claude: window closed".to_owned(),
        kind: None,
        key: Some("maint".to_owned()),
    };
    let mw_hold_json = serde_json::to_value(&mw_hold).unwrap();
    assert_eq!(mw_hold_json["key"], "maint");
    assert_eq!(
        serde_json::from_value::<Hold>(mw_hold_json).unwrap(),
        mw_hold
    );

    let legacy_ending: Ending = serde_json::from_value(json!({
        "state": "failed",
        "reason": "boom",
        "step": 1,
    }))
    .unwrap();
    assert_eq!(
        legacy_ending,
        Ending::Failed {
            reason: "boom".to_owned(),
            step: Some(1),
            failure: None,
            launch_refused: false,
        }
    );
    let legacy_ending_json = serde_json::to_value(&legacy_ending).unwrap();
    assert!(
        legacy_ending_json.get("launch_refused").is_none(),
        "{legacy_ending_json}"
    );

    let refused_ending = Ending::Failed {
        reason: "rejected".to_owned(),
        step: Some(1),
        failure: Some(json!({ "cause": "invalid", "step": 1, "reason": "rejected" })),
        launch_refused: true,
    };
    let refused_ending_json = serde_json::to_value(&refused_ending).unwrap();
    assert_eq!(refused_ending_json["launch_refused"], true);
    assert_eq!(
        serde_json::from_value::<Ending>(refused_ending_json).unwrap(),
        refused_ending
    );

    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let legacy_line_json = json!({
        "number": 1,
        "block": "agent",
        "digest": "d1",
        "summary": "claude",
        "at": Timestamp::UNIX_EPOCH,
        "failure": { "cause": "invalid", "step": 1, "reason": "unknown" },
    });
    let mut legacy_bytes = serde_json::to_vec(&legacy_line_json).unwrap();
    legacy_bytes.push(b'\n');
    let decoded_legacy = decode_lines(&paths.answers(1), &legacy_bytes, false).unwrap();
    assert!(!decoded_legacy[0].launch_refused);

    let refused_line = AnswerLine {
        launch_refused: true,
        settled: Settled::Failure(json!({ "cause": "invalid", "step": 1, "reason": "denied" })),
        ..line(1, Value::Null)
    };
    let plain_line = line(2, json!("ok"));
    let committed = commit(
        &paths,
        &first,
        first.clone(),
        &[refused_line.clone(), plain_line.clone()],
        &[],
        &[],
        &guard,
    )
    .unwrap();
    let decoded = answers(&paths, &committed).unwrap();
    assert_eq!(decoded, [refused_line, plain_line]);
    let raw = std::fs::read_to_string(paths.answers(1)).unwrap();
    let raw_lines: Vec<Value> = raw
        .lines()
        .map(|entry| serde_json::from_str(entry).unwrap())
        .collect();
    assert_eq!(raw_lines[0]["launch_refused"], true);
    assert!(raw_lines[1].get("launch_refused").is_none());
}

#[test]
fn display_log_truncated_to_shorter_non_empty_length_resets_on_commit() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let call_one = AnswerLine {
        number: 1,
        block: "workflow".to_owned(),
        summary: "first".to_owned(),
        settled: Settled::Result(json!({ "ok": true })),
        ..line(1, Value::Null)
    };
    let one = commit(
        &paths,
        &first,
        first.clone(),
        &[],
        std::slice::from_ref(&call_one),
        &[],
        &guard,
    )
    .unwrap();
    assert!(one.display_log > 5);

    crate::disk::atomic::truncate_file(&paths.calls(1), 5).unwrap();
    assert_eq!(std::fs::metadata(paths.calls(1)).unwrap().len(), 5);
    assert!(display_calls(&paths, &one).unwrap().is_empty());

    let call_two = AnswerLine {
        number: 2,
        block: "workflow".to_owned(),
        summary: "second".to_owned(),
        settled: Settled::Result(json!(42)),
        ..line(2, Value::Null)
    };
    let two = commit(
        &paths,
        &one,
        one.clone(),
        &[],
        std::slice::from_ref(&call_two),
        &[],
        &guard,
    )
    .unwrap();
    assert_eq!(
        std::fs::metadata(paths.calls(1)).unwrap().len(),
        two.display_log
    );
    assert_eq!(display_calls(&paths, &two).unwrap(), [call_two]);
}

#[test]
fn step_agents_asking_distinguishes_unended_and_ended_team_seats() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};

    let t0 = Timestamp::from_second(1_700_000_000).unwrap();
    let mut seat = crate::testkit::agent_state("codex", "helper", t0);
    seat.launch_id = Some("launch-helper".to_owned().into());
    let seat_id = seat_launch(&seat);

    seat.status = crate::agents::AgentStatus::Running;
    assert!(!StepAgents::new(&[], std::slice::from_ref(&seat)).asking(&seat_id));

    seat.status = crate::agents::AgentStatus::Waiting;
    assert!(StepAgents::new(&[], std::slice::from_ref(&seat)).asking(&seat_id));

    seat.status = crate::agents::AgentStatus::Idle;
    seat.raised_ask = Some(RaisedAsk {
        ask_id: crate::ids::AskId::new(),
        state: RaisedAskState::Open,
        raised_at: t0,
        basis_at: t0,
        opened_at: Some(t0),
        raised_by: None,
        text: Some("Proceed?".to_owned()),
        brief: None,
    });
    assert!(StepAgents::new(&[], std::slice::from_ref(&seat)).asking(&seat_id));

    seat.status = crate::agents::AgentStatus::Waiting;
    seat.ended_at = Some(t0);
    assert!(!StepAgents::new(&[], std::slice::from_ref(&seat)).asking(&seat_id));
}

#[test]
fn commit_skips_log_appends_when_generation_changes() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let kept_answer = line(1, json!("gen2"));
    let kept_call = AnswerLine {
        number: 2,
        block: "workflow".to_owned(),
        settled: Settled::Result(json!("call2")),
        ..line(2, Value::Null)
    };
    let (cursor, display_len) = write_log(
        &paths,
        2,
        std::slice::from_ref(&kept_answer),
        std::slice::from_ref(&kept_call),
        &guard,
    )
    .unwrap();

    let mut next = first.clone();
    next.log = cursor;
    next.display_log = display_len;
    let skipped_answer = line(99, json!("skipped"));
    let skipped_call = AnswerLine {
        number: 100,
        block: "workflow".to_owned(),
        settled: Settled::Result(json!("skipped")),
        ..line(100, Value::Null)
    };
    let committed = commit(
        &paths,
        &first,
        next,
        &[skipped_answer],
        &[skipped_call],
        &[],
        &guard,
    )
    .unwrap();
    assert_eq!(committed.log, cursor);
    assert_eq!(committed.display_log, display_len);
    assert_eq!(answers(&paths, &committed).unwrap(), [kept_answer]);
    assert_eq!(display_calls(&paths, &committed).unwrap(), [kept_call]);
}

#[test]
fn protected_paths_starts_with_checkout_and_includes_an_open_called_workflows_place() {
    let checkout = PathBuf::from("/repo");
    let mut rec = Record::sample(WorkflowRunId::new(), &checkout);
    let make_step =
        |number: u64, parent: Option<u64>, block: &str, cwd: &str, work: Work| OpenStep {
            number,
            parent,
            block: block.to_owned(),
            object: json!({ "cwd": cwd }),
            digest: String::new(),
            phase: None,
            summary: String::new(),
            opened: Timestamp::UNIX_EPOCH,
            attempt: 0,
            expires: None,
            paused: None,
            work,
            last_look: None,
        };
    rec.open.insert(
        1,
        make_step(
            1,
            None,
            "workflow",
            "sub",
            Work::Workflow {
                give_up: None,
                skip_capacity: None,
            },
        ),
    );
    rec.open
        .insert(2, make_step(2, Some(1), "shell", "leaf", Work::Due));
    rec.open.insert(
        3,
        make_step(
            3,
            Some(1),
            "workflow",
            "nested",
            Work::Workflow {
                give_up: None,
                skip_capacity: None,
            },
        ),
    );
    assert_eq!(
        rec.protected_paths().collect::<Vec<_>>(),
        vec![
            PathBuf::from("/repo"),
            PathBuf::from("/repo/sub"),
            PathBuf::from("/repo/sub"),
            PathBuf::from("/repo/sub/nested"),
        ]
    );
}

#[test]
fn answer_line_input_null_round_trips_apart_from_absent() {
    let (_dir, state, paths) = home();
    let (first, guard) = created(&state, &paths);
    let null_line = AnswerLine {
        input: Some(Value::Null),
        ..line(1, json!("with_null"))
    };
    let absent_line = AnswerLine {
        input: None,
        ..line(2, json!("absent"))
    };
    let next = commit(
        &paths,
        &first,
        first.clone(),
        &[null_line.clone(), absent_line.clone()],
        &[null_line, absent_line],
        &[],
        &guard,
    )
    .unwrap();
    assert_eq!(
        answers(&paths, &next)
            .unwrap()
            .into_iter()
            .map(|entry| entry.input)
            .collect::<Vec<_>>(),
        vec![Some(Value::Null), None]
    );
    assert_eq!(
        display_calls(&paths, &next)
            .unwrap()
            .into_iter()
            .map(|entry| entry.input)
            .collect::<Vec<_>>(),
        vec![Some(Value::Null), None]
    );
}

#[test]
fn seal_returns_existing_copy_and_removes_staging_when_target_exists() {
    let dir = tempfile::tempdir().unwrap();
    let first = Sealed {
        name: "first.js".to_owned(),
        origin_dir: None,
        directory: false,
        sealed_root: None,
        sealed_rel: None,
        tier: Some(crate::agents::WorkflowTier::Doorway),
        refusal: None,
    };
    let second = Sealed {
        name: "second.js".to_owned(),
        ..first.clone()
    };
    let at = dir.path().join("files/1/root");
    assert_eq!(seal(&at, &first, SealFrom::Text("first")).unwrap(), first);
    assert_eq!(seal(&at, &second, SealFrom::Text("second")).unwrap(), first);
    assert_eq!(
        std::fs::read_to_string(copy_dir(&at).join("workflow.js")).unwrap(),
        "first"
    );
    assert_eq!(
        std::fs::read_dir(dir.path().join("files/1"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn a_directory_symlink_cycle_inside_the_directory_is_copied_once() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("flow");
    std::fs::create_dir_all(origin.join("sub")).unwrap();
    std::fs::write(origin.join("workflow.js"), "return 1").unwrap();
    std::fs::write(origin.join("sub/file.txt"), "ok").unwrap();
    let loop_name = "l".repeat(240);
    std::os::unix::fs::symlink("..", origin.join("sub").join(&loop_name)).unwrap();
    std::os::unix::fs::symlink("sub", origin.join("sib_link")).unwrap();
    let outcome = Sealed {
        name: "workflow.js".to_owned(),
        origin_dir: Some(origin.clone()),
        directory: true,
        sealed_root: None,
        sealed_rel: None,
        tier: Some(crate::agents::WorkflowTier::Doorway),
        refusal: None,
    };
    let at = dir.path().join("files/1/root");
    assert_eq!(
        seal(&at, &outcome, SealFrom::Dir(&origin)).unwrap(),
        outcome
    );
    assert_eq!(
        std::fs::read_to_string(copy_dir(&at).join("sub/file.txt")).unwrap(),
        "ok"
    );
    assert_eq!(
        std::fs::read_to_string(copy_dir(&at).join("sib_link/file.txt")).unwrap(),
        "ok"
    );
    assert!(!copy_dir(&at).join("sub").join(&loop_name).exists());
    assert!(!copy_dir(&at).join("sib_link").join(&loop_name).exists());
}

#[test]
fn timeout_agent_treats_ended_waiting_row_as_at_rest() {
    use crate::agents::{AgentState, AgentStatus, AskKind, OpenAsk};

    let (_dir, state, _paths) = home();
    let ts = |s: i64| Timestamp::from_second(1_700_000_000 + s).unwrap();
    let mut row = AgentState::stub("claude", "ended-wait", AgentStatus::Waiting);
    row.turn_started_at = Some(ts(5));
    row.waiting_since = Some(ts(10));
    row.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: AskKind::Question,
        detail: Some("Still waiting?".to_owned()),
        native_key: None,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
        since: ts(10),
    });
    row.finished_at = Some(ts(20));
    row.ended_at = Some(ts(20));
    row.last_activity = ts(20);

    let agent = TimeoutAgent::from_agent(&state, Some(&row));
    assert_eq!(agent.state, TimeoutAgentState::AtRest);
    assert_eq!(agent.since, Some(ts(20)));
    assert_eq!(agent.ask, None);
}

#[test]
fn timeout_agent_pairs_since_and_text_from_the_same_actionable_ask() {
    use crate::agents::context::PermissionSettle;
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::agents::{AgentContext, AgentState, AgentStatus, AskKind, OpenAsk, PermissionMode};

    let (_dir, state, _paths) = home();
    let ts = |s: i64| Timestamp::from_second(1_700_000_000 + s).unwrap();
    let mut row = AgentState::stub("codex", "settled-native", AgentStatus::Waiting);
    row.mode = Some(PermissionMode::Auto);
    row.waiting_since = Some(ts(18));
    row.last_activity = ts(19);
    row.open_ask = Some(OpenAsk {
        extra_questions: 0,
        id: crate::ids::AskId::new(),
        kind: AskKind::Permission,
        detail: Some("Allow rm -rf?".to_owned()),
        native_key: None,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
        since: ts(18),
    });
    row.context = Some(AgentContext {
        permission_settle: Some(PermissionSettle {
            ask_since: ts(18),
            at: ts(19),
        }),
        ..AgentContext::new("codex", ts(19))
    });
    row.raised_ask = Some(RaisedAsk {
        ask_id: crate::ids::AskId::new(),
        state: RaisedAskState::Open,
        raised_at: ts(5),
        basis_at: ts(5),
        opened_at: Some(ts(5)),
        raised_by: None,
        text: Some("Ship release?".to_owned()),
        brief: None,
    });
    assert!(row.permission_settled());

    let with_text = TimeoutAgent::from_agent(&state, Some(&row));
    assert_eq!(with_text.state, TimeoutAgentState::AskingUser);
    assert_eq!(with_text.since, Some(ts(5)));
    assert_eq!(with_text.ask.as_deref(), Some("Ship release?"));

    row.raised_ask.as_mut().unwrap().text = None;
    let without_text = TimeoutAgent::from_agent(&state, Some(&row));
    assert_eq!(without_text.state, TimeoutAgentState::AskingUser);
    assert_eq!(without_text.since, Some(ts(5)));
    assert_eq!(
        without_text.ask, None,
        "a settled native ask detail must not bleed onto a textless raised ask"
    );
}

#[test]
fn record_give_up_inherits_run_deadline_and_prefers_nearest_enclosing_workflow() {
    let ts = |s: i64| Timestamp::from_second(1_700_000_000 + s).unwrap();
    let run_deadline = ts(300);
    let inner_deadline = ts(120);
    let mut rec = Record::sample(WorkflowRunId::new(), Path::new("/repo"));
    rec.give_up = Some(run_deadline);

    let make_step = |number: u64, parent: Option<u64>, block: &str, work: Work| OpenStep {
        number,
        parent,
        block: block.to_owned(),
        object: Value::Null,
        digest: String::new(),
        phase: None,
        summary: String::new(),
        opened: ts(0),
        attempt: 1,
        expires: None,
        paused: None,
        work,
        last_look: None,
    };

    let top_held = make_step(
        1,
        None,
        "agent",
        Work::Held {
            since: ts(10),
            hold: Hold::Room {
                reason: "5h headroom short".to_owned(),
                kind: None,
                key: None,
            },
        },
    );
    let wf_no_override = make_step(
        2,
        None,
        "workflow",
        Work::Workflow {
            give_up: None,
            skip_capacity: None,
        },
    );
    let child_inherits_run = make_step(3, Some(2), "agent", top_held.work.clone());
    let wf_override = make_step(
        4,
        Some(2),
        "workflow",
        Work::Workflow {
            give_up: Some(inner_deadline),
            skip_capacity: None,
        },
    );
    let child_uses_inner = make_step(5, Some(4), "agent", top_held.work.clone());

    for step in [
        &top_held,
        &wf_no_override,
        &child_inherits_run,
        &wf_override,
        &child_uses_inner,
    ] {
        rec.open.insert(step.number, step.clone());
    }

    assert_eq!(rec.give_up(&top_held), Some(run_deadline));
    assert_eq!(rec.give_up(&child_inherits_run), Some(run_deadline));
    assert_eq!(rec.give_up(&child_uses_inner), Some(inner_deadline));
}

#[test]
fn record_give_up_terminates_on_cyclic_parent_chain() {
    let ts = |s: i64| Timestamp::from_second(1_700_000_000 + s).unwrap();
    let run_deadline = ts(300);
    let mut rec = Record::sample(WorkflowRunId::new(), Path::new("/repo"));
    rec.give_up = Some(run_deadline);

    let make_wf = |number: u64, parent: Option<u64>| OpenStep {
        number,
        parent,
        block: "workflow".to_owned(),
        object: Value::Null,
        digest: String::new(),
        phase: None,
        summary: String::new(),
        opened: ts(0),
        attempt: 1,
        expires: None,
        paused: None,
        work: Work::Workflow {
            give_up: None,
            skip_capacity: None,
        },
        last_look: None,
    };
    let first = make_wf(1, Some(2));
    let second = make_wf(2, Some(1));
    rec.open.insert(1, first.clone());
    rec.open.insert(2, second);

    assert_eq!(rec.give_up(&first), Some(run_deadline));
}
