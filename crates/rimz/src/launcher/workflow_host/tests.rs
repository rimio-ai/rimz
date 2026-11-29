use super::*;

/// A team step's seats are its leader's cohort: every live seat but the leader, found even once
/// the leader has ended, and none of another team's seats, an ended seat, or an agent step's.
#[test]
fn a_team_steps_seats_are_its_leaders_live_cohort() {
    let now = Timestamp::now();
    let row = |launch: &str, team: Option<&str>, ended: bool| {
        let mut row = crate::testkit::agent_state("claude", launch, now);
        row.launch_id = Some(launch.into());
        row.team = team.map(str::to_owned);
        row.ended_at = ended.then_some(now);
        row
    };
    let run = |launch: &str, lifecycle: RunLifecycle, step: u64| {
        let mut record = RunRecord::new(
            crate::WorkspaceId::from_project_root(Path::new("/room")),
            crate::ids::AgentKind::new_unchecked("claude"),
            crate::agents::PermissionMode::Auto,
            "work".to_owned(),
            PathBuf::from("/room"),
        );
        record.launch_id = Some(launch.into());
        record.lifecycle = lifecycle;
        let pin = Pin {
            run: WorkflowRunId::new(),
            step,
            attempt: 0,
        };
        record.workflow_step = Some(pin.clone());
        (pin, record)
    };
    let seats = |pinned: &[(Pin, RunRecord)], rows: &[crate::agents::AgentState]| {
        team_seats(pinned, rows)
            .into_iter()
            .map(|seen| {
                (
                    seen.pin.step,
                    seen.launch,
                    seen.alive,
                    seen.ending.is_none(),
                )
            })
            .collect::<Vec<_>>()
    };
    let others = [
        row("seat", Some("forge"), false),
        row("gone", Some("forge"), true),
        row("rival", Some("recon"), false),
        row("solo", None, false),
    ];
    let mut actual = Vec::new();
    for leader_ended in [false, true] {
        let mut rows = vec![row("lead", Some("forge"), leader_ended)];
        rows.extend(others.iter().cloned());
        let pinned = [
            run("lead", RunLifecycle::Session, 1),
            run("solo", RunLifecycle::Turn, 2),
        ];
        actual.push(seats(&pinned, &rows));
    }
    let seat = vec![(1, "seat:claude:seat".to_owned(), true, true)];
    assert_eq!(actual, [seat.clone(), seat]);
}

#[test]
fn a_runs_report_has_one_id_per_ending() {
    let agent = crate::testkit::agent_state("claude", "lead", Timestamp::now());
    let workspace = crate::WorkspaceId::from_project_root(Path::new("/room"));
    let mut record = Record::sample(WorkflowRunId::new(), Path::new("/room"));
    let ended = |second| {
        Some(crate::store::workflow_run::Ended {
            ending: Ending::Canceled,
            at: Timestamp::from_second(second).unwrap(),
            open: Vec::new(),
        })
    };
    record.ended = ended(60);
    let first = report_message(workspace.clone(), &agent, &record).message_id;
    let again = report_message(workspace.clone(), &agent, &record).message_id;
    record.ended = ended(120);
    let resumed = report_message(workspace, &agent, &record).message_id;
    assert_eq!(
        first, again,
        "two deliveries of one ending queue one message"
    );
    assert_ne!(
        first, resumed,
        "a resumed run's second ending queues a second"
    );
}

#[test]
fn a_team_step_settles_once_its_board_reads_done() {
    let dir = tempfile::tempdir().unwrap();
    let state =
        StatePaths::for_project_root_under(&dir.path().join("project"), dir.path()).unwrap();
    std::fs::create_dir_all(state.workspace_lock.parent().unwrap()).unwrap();
    let checkout = dir.path().join("checkout");
    let mut record = RunRecord::new(
        state.workspace_id.clone(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        "work".to_owned(),
        checkout.clone(),
    );
    let pin = Pin {
        run: WorkflowRunId::new(),
        step: 1,
        attempt: 1,
    };
    record.lifecycle = RunLifecycle::Session;
    record.workflow_step = Some(pin.clone());
    record.last_message = Some("shipped".to_owned());
    crate::harness::run::create(&state, &record).unwrap();
    let room = WorkflowRoom::new(&state, &pin.run);
    let board = crate::harness::scratch::board_path(&checkout);
    std::fs::create_dir_all(board.parent().unwrap()).unwrap();
    let mut read = Vec::new();
    for stage in ["Review (@lead)", "Done"] {
        std::fs::write(&board, format!("# Board\n\nStage: {stage}\n")).unwrap();
        read.push(room.board(&pin));
    }
    assert_eq!(read, [None, Some("shipped".to_owned())]);
}

#[test]
fn a_watch_reads_no_forge_reading_older_than_its_start() {
    let dir = tempfile::tempdir().unwrap();
    let state =
        StatePaths::for_project_root_under(&dir.path().join("project"), dir.path()).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    std::fs::create_dir_all(runtime.pr_state_path().parent().unwrap()).unwrap();
    let checkout = dir.path().join("checkout");
    let scope = checkout.to_string_lossy().into_owned();
    let expr = crate::harness::when::WhenExpr::parse(&["!ci=failed".to_owned()]).unwrap();
    let since = Timestamp::now();
    let mut truths = Vec::new();
    for refreshed in [
        since - jiff::SignedDuration::from_mins(5),
        since + jiff::SignedDuration::from_secs(1),
    ] {
        crate::disk::atomic::write_temp_then_rename_cache(
            &runtime.pr_state_path(),
            &serde_json::json!({
                "path_repos": {&scope: "repo"},
                "repos": {"repo": {"ok": true, "refreshed_at_ms": refreshed.as_millisecond()}},
                "branch_ci": {&scope: "passing"},
            }),
        )
        .unwrap();
        let source = crate::harness::when::CiSource::read(&runtime);
        let now = Timestamp::now();
        let windows = crate::harness::when::WindowReadings::new(Some(&runtime), now);
        truths.push(look_at(&expr, &checkout, Some(&source), None, &windows, since, now).truth);
    }
    assert_eq!(truths, [None, Some(true)]);
}

/// A seat's `headroom` clause reads the windows of its own provider and account, never another
/// seat's, and a clause that joins windows reads each of them.
#[test]
fn a_seats_headroom_reads_its_own_provider_and_every_window_of_its_clause() {
    use crate::agents::{ProviderCapacity, RateLimitWindow, WindowSpan};
    use crate::ids::{AgentKind, LoginKey};

    let now = Timestamp::now();
    let left = |percent: u8, span: WindowSpan| RateLimitWindow {
        used_percentage: Some(100 - percent),
        resets_at: Some(now + jiff::SignedDuration::from_hours(1)),
        duration_mins: Some(span.minutes()),
        ..RateLimitWindow::default()
    };
    let claude = AgentKind::new_unchecked("claude");
    let codex = AgentKind::new_unchecked("codex");
    let windows = crate::harness::when::WindowReadings::fixed(
        now,
        std::collections::BTreeMap::from([
            (
                LoginKey::default_for(claude.clone()),
                ProviderCapacity::from_windows(vec![
                    left(90, WindowSpan::FiveHour),
                    left(30, WindowSpan::SevenDay),
                ]),
            ),
            (
                LoginKey::default_for(codex.clone()),
                ProviderCapacity::from_windows(vec![left(10, WindowSpan::FiveHour)]),
            ),
        ]),
    );
    let seat = |kind: &AgentKind, clause: Option<&str>| Seat {
        kind: kind.clone(),
        account: None,
        headroom: clause.map(|clause| ("p".to_owned(), clause.to_owned())),
    };
    let dir = tempfile::tempdir().unwrap();
    let hold = |seats: &[Seat]| short_headroom(seats, dir.path(), &windows);
    assert_eq!(
        [
            hold(&[seat(&claude, Some("5h.left>=50")), seat(&codex, None)]),
            hold(&[seat(&claude, Some("5h.left>=50 && 7d.left>=20"))]),
            hold(&[seat(&claude, Some("5h.left>=50 && 7d.left>=50"))]),
        ],
        [
            Ok(None),
            Ok(None),
            Ok(Some(
                "profile `p` waits for headroom 5h.left>=50 && 7d.left>=50".to_owned()
            )),
        ]
    );
}

/// A call's seats resolve as its launch does: an agent call's `agent` picks its provider, and
/// each team seat carries its own profile's headroom.
#[test]
fn a_calls_seats_resolve_with_its_agent_and_each_seats_own_profile() {
    let dir = tempfile::tempdir().unwrap();
    let mut machine = crate::config::MachineConfig::default();
    for (name, profile) in [
        ("lead", "agent = 'claude'\nheadroom = '5h.left>=25'"),
        ("helper", "agent = 'claude'"),
    ] {
        machine
            .agents
            .profiles
            .0
            .insert(name.to_owned(), toml::from_str(profile).unwrap());
    }
    machine.agents.teams.0.insert(
        "forge".to_owned(),
        toml::from_str(
            "leader = 'lead'\nroles = [{ role = 'lead', profile = 'lead' }, { role = 'help', profile = 'helper' }]",
        )
        .unwrap(),
    );
    let effective = crate::config::effective::load(&machine, dir.path()).unwrap();
    let read = |block, object: Value| {
        let mut seats = seats(&effective, &machine, block, &object)
            .unwrap()
            .into_iter()
            .map(|seat| {
                (
                    seat.kind.as_str().to_owned(),
                    seat.headroom.map(|(profile, _)| profile),
                )
            })
            .collect::<Vec<_>>();
        seats.sort();
        seats
    };
    let agent = serde_json::json!({"profile": "lead", "prompt": "p", "agent": "codex"});
    let team = serde_json::json!({"team": "forge", "prompt": "p", "worktree": "w"});
    assert_eq!(
        [read(BlockName::Agent, agent), read(BlockName::Team, team)],
        [
            vec![("codex".to_owned(), Some("lead".to_owned()))],
            vec![
                ("claude".to_owned(), None),
                ("claude".to_owned(), Some("lead".to_owned()))
            ],
        ]
    );
}

/// A run's launch into a checkout whose earlier agents closed starts fresh there, so a second
/// team step in one worktree, and a retry, both launch.
#[test]
fn a_runs_launch_starts_fresh_in_a_closed_checkout() {
    for (block, object) in [
        (
            BlockName::Agent,
            serde_json::json!({ "profile": "opus", "prompt": "p", "worktree": "w" }),
        ),
        (
            BlockName::Team,
            serde_json::json!({ "team": "crew", "prompt": "p", "worktree": "w" }),
        ),
    ] {
        let launch = layout_launch(block, &object, Path::new("/repo")).unwrap();
        assert!(launch.cohort.existing, "{}", block.as_str());
    }
}

/// A publish records a step's assist only for a call it answered: a step a cancel ended open, or
/// a pass dropped, settled nothing.
#[test]
fn a_publish_records_a_step_assist_only_for_the_calls_it_answered() {
    use crate::store::workflow_run::{Ended, Work};
    let before = Record::sample(WorkflowRunId::new(), Path::new("/repo"))
        .with_step(1, "answered", Work::Watch)
        .with_step(2, "dropped", Work::Watch)
        .with_step(3, "still open", Work::Watch);
    let steps = |after: &Record, settled: &[u64]| -> Vec<u64> {
        assists(&before, after, settled)
            .into_iter()
            .filter_map(|assist| match assist {
                crate::harness::assist_log::Assist::WorkflowStep { seq, .. } => Some(seq),
                _ => None,
            })
            .collect()
    };
    let mut passed = before.clone();
    passed.open.retain(|number, _| *number == 3);
    assert_eq!(steps(&passed, &[1]), [1]);
    let mut canceled = before.clone();
    canceled.open.clear();
    canceled.ended = Some(Ended {
        ending: Ending::Canceled,
        at: Timestamp::UNIX_EPOCH,
        open: vec![1, 2, 3],
    });
    assert_eq!(steps(&canceled, &[]), Vec::<u64>::new());
}
