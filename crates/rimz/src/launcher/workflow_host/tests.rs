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
        let mut seats = seats(&effective, &machine, block, &object, None)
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
        let launch = layout_launch(block, &object, Path::new("/repo"), None).unwrap();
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

fn load_embedded_workflow_fixture(
    home: &Path,
) -> (
    crate::config::MachineConfig,
    crate::config::effective::LaunchAgents,
) {
    let write = |rel: &str, body: &str| {
        let path = home.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    write(
        "agents/triager.md",
        "---\ndescription: Shared triager\nagent: claude\n---\nShared triager.\n",
    );
    write(
        "agents/shared_only.md",
        "---\ndescription: Shared only\nagent: claude\n---\nShared only.\n",
    );
    write(
        "agents/broken.md",
        "---\ndescription: Healthy shared\nagent: claude\n---\nHealthy shared broken namesake.\n",
    );
    write(
        "teams/forge.md",
        "---\ndescription: Forge team\nleader: triager\nstages: [Plan]\nroles:\n  - role: triager\n    agent: triager\n    owns: [Plan]\n---\nForge pipeline.\n",
    );
    write(
        "workflows/land/workflow.js",
        "export const meta = { name: 'land' }\nexport default async function () {}\n",
    );
    write(
        "workflows/land/agents/triager.md",
        "---\ndescription: Embedded triager\nagent: codex\nheadroom: 5h.left>=40\n---\nEmbedded triager.\n",
    );
    write(
        "workflows/land/agents/land_only.md",
        "---\ndescription: Land only\nagent: codex\n---\nLand only.\n",
    );
    write(
        "workflows/land/agents/broken.md",
        "---\ndescription: Broken embedded\nagent: nonexistent_parent\n---\nBroken embedded.\n",
    );
    write(
        "workflows/child/workflow.js",
        "export const meta = { name: 'child' }\nexport default async function () {}\n",
    );
    write(
        "workflows/child/agents/triager.md",
        "---\ndescription: Child triager\nagent: pi\nheadroom: 5h.left>=20\n---\nChild triager.\n",
    );
    write(
        "workflows/child/agents/child_only.md",
        "---\ndescription: Child only\nagent: codex\n---\nChild only.\n",
    );
    let mut machine = crate::config::MachineConfig::default();
    let loaded = crate::config::definitions::load(
        home,
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &home.join("config.toml"),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    );
    machine.agents.profiles = loaded.agent_profiles;
    machine.subagents.profiles = loaded.subagent_profiles;
    machine.agents.teams = loaded.teams;
    machine.notices.failed_definitions = loaded.failed;
    machine.notices.failed_teams = loaded.failed_teams;
    machine.notices.definition_errors = loaded.errors;
    let effective = crate::config::effective::load(&machine, home).unwrap();
    (machine, effective)
}

#[test]
fn embedded_workflow_seats_and_layout_launch_qualify_owner_agent_only_and_isolate_workflows() {
    let dir = tempfile::tempdir().unwrap();
    let (machine, effective) = load_embedded_workflow_fixture(dir.path());

    let triager = serde_json::json!({ "profile": "triager", "prompt": "p" });
    let land_seats = seats(
        &effective,
        &machine,
        BlockName::Agent,
        &triager,
        Some("land"),
    )
    .unwrap();
    assert_eq!(land_seats.len(), 1);
    assert_eq!(land_seats[0].kind.as_str(), "codex");
    assert_eq!(
        land_seats[0].headroom,
        Some(("land~triager".to_owned(), "5h.left>=40".to_owned()))
    );

    let child_seats = seats(
        &effective,
        &machine,
        BlockName::Agent,
        &triager,
        Some("child"),
    )
    .unwrap();
    assert_eq!(child_seats.len(), 1);
    assert_eq!(child_seats[0].kind.as_str(), "pi");
    assert_eq!(
        child_seats[0].headroom,
        Some(("child~triager".to_owned(), "5h.left>=20".to_owned()))
    );

    let with_override = serde_json::json!({
        "profile": "triager",
        "agent": "triager",
        "prompt": "p",
    });
    let land_launch = layout_launch(
        BlockName::Agent,
        &with_override,
        dir.path(),
        Some(("land", &effective, &machine.agents.commands)),
    )
    .unwrap();
    assert_eq!(land_launch.spec.as_deref(), Some("land~triager"));
    assert_eq!(land_launch.overrides.agent.as_deref(), Some("land~triager"));

    let child_launch = layout_launch(
        BlockName::Agent,
        &with_override,
        dir.path(),
        Some(("child", &effective, &machine.agents.commands)),
    )
    .unwrap();
    assert_eq!(child_launch.spec.as_deref(), Some("child~triager"));
    assert_eq!(
        child_launch.overrides.agent.as_deref(),
        Some("child~triager")
    );

    // A workflow cannot resolve another workflow's embedded profile, bare or qualified.
    for (owner, profile) in [
        (Some("land"), "child_only"),
        (Some("land"), "child~child_only"),
        (Some("land"), "child~triager"),
        (Some("child"), "land_only"),
        (Some("child"), "land~land_only"),
        (Some("child"), "land~triager"),
        (None, "land~triager"),
        (None, "child~triager"),
    ] {
        let call = serde_json::json!({ "profile": profile, "prompt": "p" });
        assert!(
            seats(&effective, &machine, BlockName::Agent, &call, owner).is_err(),
            "owner {owner:?} must not resolve {profile}"
        );
    }

    let unowned_seats = seats(&effective, &machine, BlockName::Agent, &triager, None).unwrap();
    assert_eq!(unowned_seats.len(), 1);
    assert_eq!(unowned_seats[0].kind.as_str(), "claude");
    assert_eq!(unowned_seats[0].headroom, None);

    let unowned_launch = layout_launch(BlockName::Agent, &triager, dir.path(), None).unwrap();
    assert_eq!(unowned_launch.spec.as_deref(), Some("triager"));

    let team_call = serde_json::json!({ "team": "forge", "prompt": "p", "worktree": "w" });
    for owner in ["land", "child"] {
        let team_seats = seats(
            &effective,
            &machine,
            BlockName::Team,
            &team_call,
            Some(owner),
        )
        .unwrap();
        assert_eq!(team_seats.len(), 1, "{owner}");
        assert_eq!(team_seats[0].kind.as_str(), "claude", "{owner}");
        assert_eq!(team_seats[0].headroom, None, "{owner}");
        let team_launch = layout_launch(
            BlockName::Team,
            &team_call,
            dir.path(),
            Some((owner, &effective, &machine.agents.commands)),
        )
        .unwrap();
        assert_eq!(team_launch.spec.as_deref(), Some("forge"), "{owner}");
    }

    let broken = serde_json::json!({ "profile": "broken", "prompt": "p" });
    let err = seats(
        &effective,
        &machine,
        BlockName::Agent,
        &broken,
        Some("land"),
    )
    .err()
    .expect("broken embedded profile must fail instead of falling back to shared namesake")
    .to_string();
    assert!(
        err.contains("broken.md") && err.contains("nonexistent_parent"),
        "expected broken embedded definition detail: {err}"
    );

    // Inline roles keep their role suffix while qualifying the embedded cell word.
    for (raw, expected_spec) in [
        ("triager:critic", "land~triager:critic"),
        ("triager-fast:critic", "land~triager-fast:critic"),
    ] {
        let with_role = serde_json::json!({ "profile": raw, "prompt": "p" });
        let role_seats = seats(
            &effective,
            &machine,
            BlockName::Agent,
            &with_role,
            Some("land"),
        )
        .unwrap();
        assert_eq!(role_seats.len(), 1, "{raw}");
        assert_eq!(role_seats[0].kind.as_str(), "codex", "{raw}");
        assert_eq!(
            role_seats[0].headroom,
            Some(("land~triager".to_owned(), "5h.left>=40".to_owned())),
            "{raw}"
        );
        let role_launch = layout_launch(
            BlockName::Agent,
            &with_role,
            dir.path(),
            Some(("land", &effective, &machine.agents.commands)),
        )
        .unwrap();
        assert_eq!(role_launch.spec.as_deref(), Some(expected_spec), "{raw}");
    }

    let broken_role = serde_json::json!({ "profile": "broken:critic", "prompt": "p" });
    let err = seats(
        &effective,
        &machine,
        BlockName::Agent,
        &broken_role,
        Some("land"),
    )
    .err()
    .expect("broken embedded profile with inline role must fail")
    .to_string();
    assert!(
        err.contains("broken.md") && err.contains("nonexistent_parent"),
        "expected broken embedded detail with inline role: {err}"
    );
}

#[test]
fn embedded_workflow_schedule_refuses_embedded_profile_and_agent_override() {
    let dir = tempfile::tempdir().unwrap();
    let (machine, effective) = load_embedded_workflow_fixture(dir.path());
    let load = || Ok((effective.clone(), machine.agents.commands.clone()));
    let booking = |tool: &str, arguments: Value| {
        serde_json::json!({
            "name": "later",
            "trigger": "at",
            "value": "5m",
            "tool": tool,
            "arguments": arguments,
        })
    };

    let err = refuse_embedded_schedule(
        "land",
        &booking(
            "agent",
            serde_json::json!({ "profile": "triager", "prompt": "p" }),
        ),
        load,
    )
    .unwrap_err();
    assert!(
        err.contains("triager")
            && err.contains("land")
            && err.contains("outside the run")
            && err.contains("shared"),
        "unexpected schedule refusal: {err}"
    );

    for raw in ["triager-fast", "triager:critic", "triager-fast:critic"] {
        let err = refuse_embedded_schedule(
            "land",
            &booking(
                "agent",
                serde_json::json!({ "profile": raw, "prompt": "p" }),
            ),
            load,
        )
        .unwrap_err();
        assert!(err.contains(raw) && err.contains("land"), "{raw}: {err}");
    }

    let err = refuse_embedded_schedule(
        "land",
        &booking(
            "agent",
            serde_json::json!({ "profile": "shared_only", "agent": "triager", "prompt": "p" }),
        ),
        load,
    )
    .unwrap_err();
    assert!(err.contains("triager") && err.contains("land"), "{err}");

    assert!(
        refuse_embedded_schedule(
            "land",
            &booking(
                "agent",
                serde_json::json!({ "profile": "shared_only", "prompt": "p" }),
            ),
            load,
        )
        .is_ok()
    );
    let child_err = refuse_embedded_schedule(
        "child",
        &booking(
            "agent",
            serde_json::json!({ "profile": "child_only", "prompt": "p" }),
        ),
        load,
    )
    .unwrap_err();
    assert!(
        child_err.contains("child_only")
            && child_err.contains("child")
            && child_err.contains("outside the run")
            && child_err.contains("shared"),
        "unexpected child schedule refusal: {child_err}"
    );
    assert!(
        refuse_embedded_schedule(
            "child",
            &booking(
                "agent",
                serde_json::json!({ "profile": "land_only", "prompt": "p" }),
            ),
            load,
        )
        .is_ok()
    );
    assert!(
        refuse_embedded_schedule(
            "land",
            &booking("shell", serde_json::json!({ "command": "echo hi" })),
            || Err("effective config must not load for non-agent schedules".to_owned()),
        )
        .is_ok()
    );
}

#[test]
fn layout_launch_places_agent_from_base_and_leaves_team_and_worktree_untouched() {
    let base = Path::new("/other/checkout");
    let plain = layout_launch(
        BlockName::Agent,
        &serde_json::json!({ "profile": "claude", "prompt": "p" }),
        base,
        None,
    )
    .unwrap();
    assert_eq!(plain.cwd.as_deref(), Some(base));
    assert_eq!(plain.cohort.worktree, None);

    let sub = layout_launch(
        BlockName::Agent,
        &serde_json::json!({ "profile": "claude", "prompt": "p", "cwd": "pkg" }),
        base,
        None,
    )
    .unwrap();
    assert_eq!(sub.cwd.as_deref(), Some(Path::new("/other/checkout/pkg")));

    let agent_wt = layout_launch(
        BlockName::Agent,
        &serde_json::json!({ "profile": "claude", "prompt": "p", "worktree": "feat" }),
        base,
        None,
    )
    .unwrap();
    assert_eq!(agent_wt.cwd, None);
    assert_eq!(agent_wt.cohort.worktree.as_deref(), Some("feat"));

    let team = layout_launch(
        BlockName::Team,
        &serde_json::json!({ "team": "forge", "prompt": "p", "worktree": "feat" }),
        base,
        None,
    )
    .unwrap();
    assert_eq!(team.cwd, None);
    assert_eq!(team.cohort.worktree.as_deref(), Some("feat"));
}

#[test]
fn seen_launches_reports_asking_for_live_agents_leaders_and_follower_seats() {
    let dir = tempfile::tempdir().unwrap();
    let state =
        StatePaths::for_project_root_under(&dir.path().join("project"), dir.path()).unwrap();
    let now = Timestamp::from_second(1_000).unwrap();
    let waited = Timestamp::from_second(900).unwrap();
    let seat_waited = Timestamp::from_second(950).unwrap();

    let agent_row = |launch: &str,
                     team: Option<&str>,
                     status: crate::agents::AgentStatus,
                     waiting_since: Option<Timestamp>| {
        let mut row = crate::testkit::agent_state("claude", launch, now);
        row.launch_id = Some(launch.into());
        row.team = team.map(str::to_owned);
        row.status = status;
        row.waiting_since = waiting_since;
        row
    };
    let pinned_run = |launch: &str, lifecycle: RunLifecycle, status: RunStatus, step: u64| {
        let mut record = RunRecord::new(
            state.workspace_id.clone(),
            crate::ids::AgentKind::new_unchecked("claude"),
            crate::agents::PermissionMode::Auto,
            "work".to_owned(),
            PathBuf::from("/room"),
        );
        record.launch_id = Some(launch.into());
        record.lifecycle = lifecycle;
        record.status = status;
        let pin = Pin {
            run: WorkflowRunId::new(),
            step,
            attempt: 1,
        };
        record.workflow_step = Some(pin.clone());
        (pin, record)
    };

    let pinned = [
        pinned_run("stamped", RunLifecycle::Turn, RunStatus::Running, 1),
        pinned_run("unstamped", RunLifecycle::Turn, RunStatus::Running, 2),
        pinned_run("busy", RunLifecycle::Turn, RunStatus::Running, 3),
        pinned_run("done", RunLifecycle::Turn, RunStatus::Completed, 4),
        pinned_run("lead", RunLifecycle::Session, RunStatus::Running, 5),
    ];
    let rows = [
        agent_row(
            "stamped",
            None,
            crate::agents::AgentStatus::Waiting,
            Some(waited),
        ),
        agent_row("unstamped", None, crate::agents::AgentStatus::Waiting, None),
        agent_row("busy", None, crate::agents::AgentStatus::Running, None),
        agent_row(
            "done",
            None,
            crate::agents::AgentStatus::Waiting,
            Some(waited),
        ),
        agent_row(
            "lead",
            Some("forge"),
            crate::agents::AgentStatus::Running,
            None,
        ),
        agent_row(
            "seat1",
            Some("forge"),
            crate::agents::AgentStatus::Waiting,
            Some(seat_waited),
        ),
    ];

    let seen = seen_launches(&state, &pinned, &rows, now);
    let asking_of = |step: u64, seat: bool| {
        seen.iter()
            .find(|s| s.pin.step == step && s.launch.starts_with("seat:") == seat)
            .unwrap()
            .asking
    };
    assert_eq!(asking_of(1, false), Some(waited));
    assert_eq!(asking_of(2, false), Some(now));
    assert_eq!(asking_of(3, false), None);
    assert_eq!(
        asking_of(4, false),
        None,
        "terminal run never reports asking"
    );
    assert_eq!(asking_of(5, false), None, "busy team leader");
    assert_eq!(
        asking_of(5, true),
        Some(seat_waited),
        "asking follower seat"
    );
}
