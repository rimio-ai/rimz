use super::*;

fn machine_scope(name: &str) -> StepScope {
    StepScope::Workflow {
        name: name.to_owned(),
        tier: WorkflowTier::Machine,
    }
}

fn repo_scope(name: &str) -> StepScope {
    StepScope::Workflow {
        name: name.to_owned(),
        tier: WorkflowTier::Repo,
    }
}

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

fn write_fixture_file(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

type RecordedStep = (String, Vec<String>, Option<crate::agents::Automation>);

struct InspectRoom {
    inner: WorkflowRoom,
    state: StatePaths,
    recorded: std::cell::RefCell<Vec<RecordedStep>>,
}

impl Room for InspectRoom {
    fn now(&self) -> Timestamp {
        self.inner.now()
    }
    fn zone(&self) -> jiff::tz::TimeZone {
        self.inner.zone()
    }
    fn me(&self) -> Process {
        self.inner.me()
    }
    fn alive(&self, process: &Process) -> bool {
        self.inner.alive(process)
    }
    fn admit(&self) -> Admit {
        self.inner.admit()
    }
    fn launch(
        &self,
        block: BlockName,
        object: &Value,
        base: &Path,
        pin: &Pin,
        skip: bool,
        scope: &StepScope,
        _prior_hold: Option<&crate::store::workflow_run::Hold>,
    ) -> Launched {
        let label = object
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let machine = crate::config::MachineConfig::load_lenient();
        let project_root = match self.inner.project_root() {
            Ok(root) => root,
            Err(error) => return Launched::Refused(format!("{error:#}")),
        };
        let effective = match crate::config::effective::load(&machine, &project_root) {
            Ok(effective) => effective,
            Err(error) => return Launched::Refused(format!("{error:#}")),
        };
        let resolved = match resolve_call_seats(&effective, &machine, block, object, scope) {
            Ok(seats) => seats
                .into_iter()
                .map(|seat| seat.kind.as_str().to_owned())
                .collect(),
            Err(error) => return Launched::Refused(format!("{error:#}")),
        };
        let req = match self
            .inner
            .build_open_request_for_test(block, object, base, pin, skip, scope)
        {
            Ok(req) => req,
            Err(error) => return Launched::Refused(error),
        };
        self.recorded
            .borrow_mut()
            .push((label.clone(), resolved, req.automation));
        Launched::Started {
            launches: vec![format!("L-{}", pin.step)],
            handle: Some(format!("@{label}")),
        }
    }
    fn launches(&self, _run: &WorkflowRunId) -> Result<Vec<crate::harness::workflow_run::Seen>> {
        let record = crate::store::workflow_run::load(&self.state.workflow_run(&self.inner.run))
            .unwrap()
            .unwrap();
        let mut seen = Vec::new();
        for step in record.open.values() {
            if let crate::store::workflow_run::Work::Launch { launches, handle } = &step.work {
                for launch in launches {
                    seen.push(crate::harness::workflow_run::Seen {
                        pin: Pin {
                            run: self.inner.run.clone(),
                            step: step.number,
                            attempt: step.attempt,
                        },
                        launch: launch.clone(),
                        handle: handle.clone(),
                        alive: false,
                        ending: Some(crate::harness::workflow_run::LaunchEnding::Completed {
                            message: "done".to_owned(),
                            answer: None,
                        }),
                        asking: None,
                    });
                }
            }
        }
        Ok(seen)
    }
    fn board(&self, _pin: &Pin) -> Option<String> {
        Some("done".to_owned())
    }
    fn step_facts(
        &self,
        _block: BlockName,
        _pin: &Pin,
        _timeout: bool,
    ) -> crate::harness::workflow_run::StepFacts {
        Default::default()
    }
    fn stop_launches(&self, _launches: &[String]) -> Result<()> {
        Ok(())
    }
    fn kill(&self, _process: &Process, _group: bool) -> Result<()> {
        Ok(())
    }
    fn start_host(&self, _pin: &Pin) -> Result<Process> {
        anyhow::bail!("unexpected host start")
    }
    fn look(&self, _when: &str, _dir: &Path, _since: Timestamp) -> Look {
        Look {
            truth: Some(true),
            readings: Default::default(),
        }
    }
    fn book(
        &self,
        run: &WorkflowRunId,
        object: &Value,
        base: &Path,
        scope: &StepScope,
    ) -> std::result::Result<String, String> {
        self.inner.book(run, object, base, scope)
    }
    fn installed(
        &self,
        name: &str,
        allow_repo: bool,
    ) -> std::result::Result<Option<(PathBuf, bool)>, String> {
        self.inner.installed(name, allow_repo)
    }
}

fn run_inspected_origin(
    state: &StatePaths,
    project: &Path,
    origin: crate::store::workflow_run::Origin,
    check_loads: bool,
) -> (crate::harness::workflow_run::Status, Vec<RecordedStep>) {
    let wf_id = WorkflowRunId::new();
    let inspector = std::rc::Rc::new(InspectRoom {
        inner: WorkflowRoom::new(state, &wf_id),
        state: state.clone(),
        recorded: std::cell::RefCell::new(Vec::new()),
    });
    let room: std::rc::Rc<dyn Room> = inspector.clone();
    crate::harness::workflow_run::create(
        state,
        &room,
        crate::harness::workflow_run::Start {
            id: wf_id.clone(),
            origin,
            args: None,
            checkout: project.to_path_buf(),
            max_launches: None,
            timeout: None,
            give_up: None,
            skip_capacity: true,
            starter: Starter::Hand,
            parent_run: None,
            depth: 0,
            check_loads,
        },
    )
    .unwrap();
    let mut status = crate::harness::workflow_run::advance(state, &room, &wf_id).unwrap();
    for _ in 0..32 {
        if status.ended.is_some() {
            break;
        }
        status = crate::harness::workflow_run::advance(state, &room, &wf_id).unwrap();
    }
    let recorded = inspector.recorded.borrow().clone();
    (status, recorded)
}

fn resolve_call_layout_seats(
    effective: &crate::config::effective::LaunchAgents,
    machine: &crate::config::MachineConfig,
    block: BlockName,
    object: &Value,
    scope: &StepScope,
    checkout: &Path,
    facts: &crate::launcher::seat_resolver::ResolveFacts,
) -> Result<(
    Vec<crate::launcher::seat_resolver::ResolvedSeat>,
    crate::config::effective::ProfileScope,
)> {
    let launch = layout_launch(block, object, checkout, scope).map_err(anyhow::Error::msg)?;
    let crate::launcher::LayoutAsk::Fresh { seat, knobs } = &launch.ask else {
        anyhow::bail!("workflow call must produce a fresh launch");
    };
    let embedded = step_admission(scope, effective)?;
    let pass_request = crate::launcher::seat_resolver::LayoutPassRequest {
        seat,
        knobs,
        scope: launch.profile_scope(),
        prompt: launch.prompt.as_deref(),
        budget: launch.cohort.budget,
        lane: None,
        enforce_name_cardinality: launch.name.is_some(),
        embedded,
        teams_scene: launch.teams_scene,
        one_seat: launch.one_seat,
        single_agent_only: false,
        call: launch.call.as_ref(),
        leader_default_mode: (block == BlockName::Agent)
            .then_some(crate::agents::PermissionMode::Auto),
        disallow_team: block == BlockName::Agent,
        cohort_probe: None,
    };
    let chain = crate::harness::middleware::Chain::empty();
    let pass = match crate::launcher::seat_resolver::resolve_layout_pass_with_chain(
        &pass_request,
        None,
        machine,
        effective,
        facts,
        &chain,
        None,
    )
    .map_err(|err| err.error.source)?
    {
        crate::launcher::seat_resolver::LayoutPassOutcome::Ready(pass) => *pass,
        crate::launcher::seat_resolver::LayoutPassOutcome::Hold { reason, .. } => {
            anyhow::bail!("unexpected hold: {reason}")
        }
    };
    Ok((pass.seats, launch.profile_scope()))
}

fn resolve_call_seats(
    effective: &crate::config::effective::LaunchAgents,
    machine: &crate::config::MachineConfig,
    block: BlockName,
    object: &Value,
    scope: &StepScope,
) -> Result<Vec<Seat>> {
    let tmp = tempfile::tempdir()?;
    let state = StatePaths::for_project_root_under(&tmp.path().join("project"), tmp.path())?;
    let runtime = RuntimePaths::for_state(&state)?;
    let facts = crate::launcher::seat_resolver::ResolveFacts::read(
        &runtime,
        &state,
        tmp.path(),
        machine,
        Timestamp::now(),
    );
    let (seats, profile_scope) =
        resolve_call_layout_seats(effective, machine, block, object, scope, tmp.path(), &facts)?;
    Ok(seats
        .into_iter()
        .map(|seat| Seat {
            kind: seat.cell.kind.clone(),
            account: Some(seat.login.name().clone()),
            headroom: seat_headroom(&seat.cell, effective, profile_scope),
        })
        .collect())
}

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
        let mut seats =
            resolve_call_seats(&effective, &machine, block, &object, &StepScope::Doorway)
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
    let harness_alone = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Agent,
        &serde_json::json!({"profile": "lead", "prompt": "p", "harness": "codex"}),
        &StepScope::Doorway,
    )
    .err()
    .expect("workflow agent block with harness alone must refuse")
    .to_string();
    assert!(
        harness_alone.contains("Agent profile `lead`")
            && harness_alone.contains("`harness` alone does not change the model")
            && !harness_alone.contains("--model")
            && !harness_alone.contains("--tier")
            && !harness_alone.contains("--harness"),
        "{harness_alone}"
    );
    let agent = serde_json::json!({
        "profile": "lead",
        "prompt": "p",
        "harness": "codex",
        "model": "gpt-5.4",
    });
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
        let launch =
            layout_launch(block, &object, Path::new("/repo"), &StepScope::Doorway).unwrap();
        assert!(launch.cohort.existing, "{}", block.as_str());
    }
}

#[test]
fn layout_launch_normalizes_padded_and_blank_model_and_effort() {
    let padded = layout_launch(
        BlockName::Agent,
        &serde_json::json!({
            "profile": "opus",
            "prompt": "p",
            "model": " opus ",
            "effort": " high ",
        }),
        Path::new("/repo"),
        &StepScope::Doorway,
    )
    .unwrap();
    let crate::launcher::LayoutAsk::Fresh { seat, .. } = &padded.ask else {
        panic!("expected fresh ask");
    };
    assert_eq!(seat.model.as_deref(), Some("opus"));
    assert_eq!(seat.effort.as_deref(), Some("high"));

    let blank = layout_launch(
        BlockName::Agent,
        &serde_json::json!({
            "profile": "opus",
            "prompt": "p",
            "model": "   ",
            "effort": "\t ",
        }),
        Path::new("/repo"),
        &StepScope::Doorway,
    )
    .unwrap();
    let crate::launcher::LayoutAsk::Fresh { seat, .. } = &blank.ask else {
        panic!("expected fresh ask");
    };
    assert_eq!(seat.model, None);
    assert_eq!(seat.effort, None);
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

#[test]
fn task_started_run_emits_workflow_start_on_the_launch_outcome_not_the_starting_publish() {
    use crate::harness::assist_log::Assist;
    use crate::store::workflow_run::{Process, Starter, Work};

    let mut base =
        Record::sample(WorkflowRunId::new(), Path::new("/repo")).with_step(1, "agent", Work::Due);
    base.open.get_mut(&1).unwrap().block = "agent".to_owned();
    base.starter = Starter::Task {
        task: "nightly".to_owned(),
        fire: crate::ids::FireId::new(&crate::ids::TaskId::new()),
        evidence: None,
        facts: Value::Null,
        manual: false,
        booked_by: Vec::new(),
        booked_tier: None,
        on: None,
    };

    let mut starting = base.clone();
    starting.launches = 1;
    starting.open.get_mut(&1).unwrap().attempt = 1;
    starting.open.get_mut(&1).unwrap().work = Work::Starting {
        starter: Process {
            pid: 1,
            start: None,
        },
    };
    assert!(
        assists(&base, &starting, &[]).is_empty(),
        "starting publish must not emit WorkflowStart before launch outcome: {:?}",
        assists(&base, &starting, &[])
    );

    let mut launched = starting.clone();
    launched.open.get_mut(&1).unwrap().work = Work::Launch {
        launches: vec!["L1".to_owned()],
        handle: Some("@a".to_owned()),
    };
    let on_launch = assists(&starting, &launched, &[]);
    assert_eq!(
        on_launch.len(),
        1,
        "leaving Starting into Launch must emit one WorkflowStart: {on_launch:?}"
    );
    assert!(matches!(on_launch[0], Assist::WorkflowStart { .. }));
}

fn load_embedded_workflow_fixture(
    home: &Path,
) -> (
    crate::config::MachineConfig,
    crate::config::effective::LaunchAgents,
) {
    let write = |rel: &str, body: &str| write_fixture_file(home, rel, body);
    write(
        "agents/triager.md",
        "---\ndescription: Shared triager\nharness: claude\n---\nShared triager.\n",
    );
    write(
        "agents/shared_only.md",
        "---\ndescription: Shared only\nharness: claude\n---\nShared only.\n",
    );
    write(
        "agents/broken.md",
        "---\ndescription: Healthy shared\nharness: claude\n---\nHealthy shared broken namesake.\n",
    );
    write(
        "teams/forge.md",
        "---\ndescription: Forge team\nleader: triager\nstages: [Plan]\nroles:\n  - role: triager\n    profile: triager\n    owns: [Plan]\n---\nForge pipeline.\n",
    );
    write(
        "workflows/land/workflow.js",
        "export const meta = { name: 'land' }\nexport default async function () {}\n",
    );
    write(
        "workflows/land/agents/triager.md",
        "---\ndescription: Embedded triager\nharness: codex\nheadroom: 5h.left>=40\n---\nEmbedded triager.\n",
    );
    write(
        "workflows/land/agents/land_only.md",
        "---\ndescription: Land only\nharness: codex\n---\nLand only.\n",
    );
    write(
        "workflows/land/agents/broken.md",
        "---\ndescription: Broken embedded\nextends: nonexistent_parent\n---\nBroken embedded.\n",
    );
    write(
        "workflows/child/workflow.js",
        "export const meta = { name: 'child' }\nexport default async function () {}\n",
    );
    write(
        "workflows/child/agents/triager.md",
        "---\ndescription: Child triager\nharness: pi\nheadroom: 5h.left>=20\n---\nChild triager.\n",
    );
    write(
        "workflows/child/agents/child_only.md",
        "---\ndescription: Child only\nharness: codex\n---\nChild only.\n",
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
    let land_scope = machine_scope("land");
    let child_scope = machine_scope("child");
    let land_seats = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Agent,
        &triager,
        &land_scope,
    )
    .unwrap();
    assert_eq!(land_seats.len(), 1);
    assert_eq!(land_seats[0].kind.as_str(), "codex");
    assert_eq!(
        land_seats[0].headroom,
        Some(("land~triager".to_owned(), "5h.left>=40".to_owned()))
    );

    let child_seats = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Agent,
        &triager,
        &child_scope,
    )
    .unwrap();
    assert_eq!(child_seats.len(), 1);
    assert_eq!(child_seats[0].kind.as_str(), "pi");
    assert_eq!(
        child_seats[0].headroom,
        Some(("child~triager".to_owned(), "5h.left>=20".to_owned()))
    );

    let with_harness = serde_json::json!({
        "profile": "triager",
        "harness": "pi",
        "prompt": "p",
    });
    let land_launch =
        layout_launch(BlockName::Agent, &with_harness, dir.path(), &land_scope).unwrap();
    assert_eq!(land_launch.ask.spec(), Some("triager"));
    assert_eq!(
        land_launch
            .ask
            .resolve_overrides()
            .harness
            .map(crate::agents::Runtime::name),
        Some("pi")
    );
    let land_resolved = crate::harness::plan::resolve_launch(
        &effective,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        land_launch.ask.spec(),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::Workflow("land"),
    )
    .unwrap();
    assert_eq!(
        land_resolved
            .layout
            .agent_cells()
            .next()
            .unwrap()
            .launch
            .profile
            .as_deref(),
        Some("land~triager")
    );

    let child_launch =
        layout_launch(BlockName::Agent, &with_harness, dir.path(), &child_scope).unwrap();
    assert_eq!(child_launch.ask.spec(), Some("triager"));
    assert_eq!(
        child_launch
            .ask
            .resolve_overrides()
            .harness
            .map(crate::agents::Runtime::name),
        Some("pi")
    );
    let child_resolved = crate::harness::plan::resolve_launch(
        &effective,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        child_launch.ask.spec(),
        &crate::config::Selection::new(&machine.tiers),
        crate::harness::plan::EmbeddedAdmission::Workflow("child"),
    )
    .unwrap();
    assert_eq!(
        child_resolved
            .layout
            .agent_cells()
            .next()
            .unwrap()
            .launch
            .profile
            .as_deref(),
        Some("child~triager")
    );

    for bad_profile in ["~triager", "child~triager"] {
        let bad = serde_json::json!({ "profile": bad_profile, "prompt": "p" });
        assert!(
            layout_launch(BlockName::Agent, &bad, dir.path(), &land_scope).is_err(),
            "land must refuse {bad_profile}"
        );
    }

    // An embedded profile name in the harness slot is refused rather than qualified.
    let profile_as_harness = serde_json::json!({
        "profile": "triager",
        "harness": "triager",
        "prompt": "p",
    });
    assert!(
        layout_launch(
            BlockName::Agent,
            &profile_as_harness,
            dir.path(),
            &land_scope
        )
        .is_err(),
        "harness slot must never resolve an embedded profile name"
    );

    // A workflow cannot resolve another workflow's embedded profile, bare or qualified.
    for (owner, profile) in [
        (&land_scope, "child_only"),
        (&land_scope, "child~child_only"),
        (&land_scope, "child~triager"),
        (&child_scope, "land_only"),
        (&child_scope, "land~land_only"),
        (&child_scope, "land~triager"),
        (&StepScope::Doorway, "land~triager"),
        (&StepScope::Doorway, "child~triager"),
    ] {
        let call = serde_json::json!({ "profile": profile, "prompt": "p" });
        assert!(
            resolve_call_seats(&effective, &machine, BlockName::Agent, &call, owner).is_err(),
            "owner {owner:?} must not resolve {profile}"
        );
    }

    let unowned_seats = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Agent,
        &triager,
        &StepScope::Doorway,
    )
    .unwrap();
    assert_eq!(unowned_seats.len(), 1);
    assert_eq!(unowned_seats[0].kind.as_str(), "claude");
    assert_eq!(unowned_seats[0].headroom, None);

    let unowned_launch =
        layout_launch(BlockName::Agent, &triager, dir.path(), &StepScope::Doorway).unwrap();
    assert_eq!(unowned_launch.ask.spec(), Some("triager"));

    let team_call = serde_json::json!({ "team": "forge", "prompt": "p", "worktree": "w" });
    for (owner, scope) in [("land", &land_scope), ("child", &child_scope)] {
        let team_seats =
            resolve_call_seats(&effective, &machine, BlockName::Team, &team_call, scope).unwrap();
        assert_eq!(team_seats.len(), 1, "{owner}");
        assert_eq!(team_seats[0].kind.as_str(), "claude", "{owner}");
        assert_eq!(team_seats[0].headroom, None, "{owner}");
        let team_launch = layout_launch(BlockName::Team, &team_call, dir.path(), scope).unwrap();
        assert_eq!(team_launch.ask.spec(), Some("forge"), "{owner}");
    }

    let broken = serde_json::json!({ "profile": "broken", "prompt": "p" });
    let err = resolve_call_seats(&effective, &machine, BlockName::Agent, &broken, &land_scope)
        .err()
        .expect("broken embedded profile must fail instead of falling back to shared namesake")
        .to_string();
    assert!(
        err.contains("broken.md") && err.contains("nonexistent_parent"),
        "expected broken embedded definition detail: {err}"
    );

    // Inline roles keep their role suffix while qualifying the embedded cell word.
    for raw in ["triager:critic", "triager-fast:critic"] {
        let with_role = serde_json::json!({ "profile": raw, "prompt": "p" });
        let role_seats = resolve_call_seats(
            &effective,
            &machine,
            BlockName::Agent,
            &with_role,
            &land_scope,
        )
        .unwrap();
        assert_eq!(role_seats.len(), 1, "{raw}");
        assert_eq!(role_seats[0].kind.as_str(), "codex", "{raw}");
        assert_eq!(
            role_seats[0].headroom,
            Some(("land~triager".to_owned(), "5h.left>=40".to_owned())),
            "{raw}"
        );
        let role_launch =
            layout_launch(BlockName::Agent, &with_role, dir.path(), &land_scope).unwrap();
        assert_eq!(role_launch.ask.spec(), Some(raw), "{raw}");
        let resolved = crate::harness::plan::resolve_launch(
            &effective,
            crate::config::effective::ProfileScope::Agents,
            &machine.agents.commands,
            role_launch.ask.spec(),
            &crate::config::Selection::new(&machine.tiers),
            crate::harness::plan::EmbeddedAdmission::Workflow("land"),
        )
        .unwrap();
        let cell = resolved.layout.agent_cells().next().unwrap();
        assert_eq!(
            cell.launch.profile.as_deref(),
            Some("land~triager"),
            "{raw}"
        );
        assert_eq!(cell.launch.role.as_deref(), Some("critic"), "{raw}");
    }

    let broken_role = serde_json::json!({ "profile": "broken:critic", "prompt": "p" });
    let err = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Agent,
        &broken_role,
        &land_scope,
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
fn embedded_workflow_schedule_refuses_embedded_profile() {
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
        WorkflowTier::Machine,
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
            WorkflowTier::Machine,
            &booking(
                "agent",
                serde_json::json!({ "profile": raw, "prompt": "p" }),
            ),
            load,
        )
        .unwrap_err();
        assert!(err.contains(raw) && err.contains("land"), "{raw}: {err}");
    }

    assert!(
        refuse_embedded_schedule(
            "land",
            WorkflowTier::Machine,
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
        WorkflowTier::Machine,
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
            WorkflowTier::Machine,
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
            WorkflowTier::Machine,
            &booking("shell", serde_json::json!({ "command": "echo hi" })),
            || Err("effective config must not load for non-agent schedules".to_owned()),
        )
        .is_ok()
    );
    assert!(
        refuse_embedded_schedule(
            "land",
            WorkflowTier::Machine,
            &booking("workflow", serde_json::json!({ "name": "land" })),
            || Err("effective config must not load for non-agent schedules".to_owned()),
        )
        .is_ok()
    );
    let path_booking_err = refuse_embedded_schedule(
        "land",
        WorkflowTier::Machine,
        &booking("workflow", serde_json::json!({ "path": "child.js" })),
        || Err("effective config must not load for non-agent schedules".to_owned()),
    )
    .unwrap_err();
    assert!(
        path_booking_err.contains("`arguments.path`") && path_booking_err.contains("`name`"),
        "unexpected workflow path booking refusal: {path_booking_err}"
    );
}

#[test]
fn layout_launch_places_agent_from_base_and_leaves_team_and_worktree_untouched() {
    let base = Path::new("/other/checkout");
    let plain = layout_launch(
        BlockName::Agent,
        &serde_json::json!({ "profile": "claude", "prompt": "p" }),
        base,
        &StepScope::Doorway,
    )
    .unwrap();
    assert_eq!(plain.cwd.as_deref(), Some(base));
    assert_eq!(plain.cohort.worktree, None);

    let sub = layout_launch(
        BlockName::Agent,
        &serde_json::json!({ "profile": "claude", "prompt": "p", "cwd": "pkg" }),
        base,
        &StepScope::Doorway,
    )
    .unwrap();
    assert_eq!(sub.cwd.as_deref(), Some(Path::new("/other/checkout/pkg")));

    let agent_wt = layout_launch(
        BlockName::Agent,
        &serde_json::json!({ "profile": "claude", "prompt": "p", "worktree": "feat" }),
        base,
        &StepScope::Doorway,
    )
    .unwrap();
    assert_eq!(agent_wt.cwd, None);
    assert_eq!(agent_wt.cohort.worktree.as_deref(), Some("feat"));

    let team = layout_launch(
        BlockName::Team,
        &serde_json::json!({ "team": "forge", "prompt": "p", "worktree": "feat" }),
        base,
        &StepScope::Doorway,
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

#[test]
fn workflow_room_launches_attaches_raised_asks_and_reports_ask_time() {
    use crate::agents::state::{RaisedAsk, RaisedAskState};
    use crate::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal};
    use crate::ids::{AgentKind, AgentSessionId, AskId};
    use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
    use crate::store::raised::{self, Entry};
    use crate::store::workflow_run::TimeoutAgentState;
    use crate::store::writer::AgentLifecycleIntent;

    let dir = tempfile::tempdir().unwrap();
    let (state, _runtime, store, project_root) = test_room_store(dir.path());
    let now = Timestamp::now();
    let stale_waiting = now - jiff::SignedDuration::from_secs(300);
    let raised_at = now - jiff::SignedDuration::from_secs(60);
    let opened_at = now - jiff::SignedDuration::from_secs(40);
    let kind = AgentKind::new_unchecked("claude");
    let launch_id = AgentSessionId::from("launch-fixer");
    let session_id = AgentSessionId::from("sess-fixer");

    store
        .append_event(&EventEnvelope::agent_launched(
            state.workspace_id.clone(),
            "test-session",
            &kind,
            AgentLaunchPayload {
                agent_id: session_id.clone(),
                launch_id: Some(launch_id.clone()),
                system_prompt_digest: None,
                agent_name: "fixer".to_owned(),
                agent_name_explicit: false,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(project_root.display().to_string()),
                worktree_branch: None,
                prompt: Some("fix".to_owned()),
                description: None,
            },
        ))
        .unwrap();
    let mut obs =
        AgentLifecycleObservation::new(Some(session_id.clone()), LifecycleSignal::Registered);
    obs.agent_name = Some("fixer".to_owned());
    obs.launch_id = Some(launch_id.clone());
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "test-session",
            agent_kind: kind.clone(),
            event_name: "SessionStart",
            observation: &obs,
            spawned_subagents: &[],
        })
        .unwrap();
    let await_obs = AgentLifecycleObservation::new(
        Some(session_id.clone()),
        LifecycleSignal::AwaitingInput {
            detail: Some("Old prompt".to_owned()),
            kind: crate::agents::AskKind::Question,
            ask_id: None,
            native_key: None,
            extra_questions: 0,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    let mut await_env = crate::store::event::EventEnvelope::agent_lifecycle(
        state.workspace_id.clone(),
        "test-session",
        kind.as_str(),
        "Notification",
        &await_obs,
    );
    await_env.timestamp = stale_waiting;
    store.append_event(&await_env).unwrap();
    let end_obs = AgentLifecycleObservation::new(
        Some(session_id.clone()),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    store
        .append_agent_lifecycle(AgentLifecycleIntent {
            session_name: "test-session",
            agent_kind: kind.clone(),
            event_name: "Stop",
            observation: &end_obs,
            spawned_subagents: &[],
        })
        .unwrap();

    let wf_id = WorkflowRunId::new();
    let pin = Pin {
        run: wf_id.clone(),
        step: 1,
        attempt: 1,
    };
    let mut record = RunRecord::new(
        state.workspace_id.clone(),
        kind.clone(),
        crate::agents::PermissionMode::Auto,
        "fix".to_owned(),
        project_root,
    );
    record.agent_id = Some(session_id.clone());
    record.launch_id = Some(launch_id);
    record.status = RunStatus::Running;
    record.workflow_step = Some(pin.clone());
    crate::harness::run::create(&state, &record).unwrap();

    raised::raise(
        &state,
        Entry {
            kind: kind.clone(),
            agent_id: session_id.clone(),
            value: RaisedAsk {
                ask_id: AskId::new(),
                state: RaisedAskState::Open,
                raised_at,
                basis_at: raised_at,
                opened_at: Some(opened_at),
                raised_by: None,
                text: Some("Need a decision on the schema.".to_owned()),
                brief: Some("Schema decision?".to_owned()),
            },
        },
    )
    .unwrap();

    let room = WorkflowRoom::new(&state, &wf_id);
    let seen = room.launches(&wf_id).unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].asking,
        Some(opened_at),
        "WorkflowRoom::launches must attach raised asks onto Audit rows and use the ask's open time"
    );

    let facts = room.step_facts(BlockName::Agent, &pin, true);
    let at_timeout = facts.at_timeout.expect("timeout snapshot");
    assert_eq!(at_timeout.agent.state, TimeoutAgentState::AskingUser);
    assert_eq!(at_timeout.agent.since, Some(opened_at));
    assert_eq!(at_timeout.agent.ask.as_deref(), Some("Schema decision?"));

    raised::withdraw(&state, &kind, &session_id, None).unwrap();
    let after = room.launches(&wf_id).unwrap();
    assert_eq!(after[0].asking, None);
}

fn test_room_store(dir: &Path) -> (StatePaths, RuntimePaths, Store, PathBuf) {
    let project_root = dir.join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    let state = StatePaths::for_project_root_under(&project_root, dir).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let store = Store::open(state.clone(), runtime.clone()).unwrap();
    let record = crate::workspace::record::WorkspaceRecord {
        layout: crate::disk::paths::WORKSPACE_LAYOUT,
        workspace_id: state.workspace_id.clone(),
        project_root: project_root.clone(),
        worktree_root: Some(project_root.clone()),
        session_name: "test-session".to_owned(),
        root_class: crate::workspace::RootClass::Repo,
        rimz_bin: None,
        rimz_build: None,
        host_pid_ns: None,
        pins: Default::default(),
        remote_control_off: Default::default(),
        agent_shell: None,
        terminal_path: None,
        skipped: Vec::new(),
        updated_at: Timestamp::now(),
    };
    crate::workspace::record::write(&state, &record).unwrap();
    (state, runtime, store, project_root)
}

#[test]
fn step_facts_records_agent_metadata_timeout_states_heartbeats_and_live_children() {
    use crate::agents::{AgentLifecycleObservation, AskKind, LaunchParams, LifecycleSignal};
    use crate::ids::{AgentKind, AgentSessionId, AskId};
    use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
    use crate::store::workflow_run::{
        TimeoutAgentState, TimeoutChildKind, TimeoutChildStop, TimeoutSnapshot,
    };

    let dir = tempfile::tempdir().unwrap();
    let (state, runtime, store, checkout) = test_room_store(dir.path());
    let wf_id = WorkflowRunId::new();
    let room = WorkflowRoom::new(&state, &wf_id);
    let t0 = Timestamp::from_second(1_700_000_000).unwrap();
    let ts = |secs: i64| t0 + jiff::SignedDuration::from_secs(secs);

    let append_at = |mut env: EventEnvelope, at: Timestamp| {
        env.timestamp = at;
        store.append_event(&env).unwrap();
    };

    // 1) Never-registered pin (no RunRecord): NotRegistered on timeout, empty on settle.
    let missing_pin = Pin {
        run: wf_id.clone(),
        step: 1,
        attempt: 0,
    };
    let missing_settle = room.step_facts(BlockName::Agent, &missing_pin, false);
    assert_eq!(missing_settle.agent, None);
    assert_eq!(missing_settle.at_timeout, None);
    let missing_timeout = room.step_facts(BlockName::Agent, &missing_pin, true);
    assert_eq!(missing_timeout.agent, None);
    assert_eq!(
        missing_timeout.at_timeout,
        Some(TimeoutSnapshot::not_registered())
    );

    // 2) Agent at rest with heartbeat + one live subagent child and one ended child.
    let root_kind = AgentKind::new_unchecked("antigravity");
    let root_launch = AgentSessionId::from("launch_root_1");
    let root_session = AgentSessionId::from("sess-root-1");
    let pin_rest = Pin {
        run: wf_id.clone(),
        step: 2,
        attempt: 1,
    };
    let mut root_run = RunRecord::new(
        state.workspace_id.clone(),
        root_kind.clone(),
        crate::agents::PermissionMode::Auto,
        "sweep".to_owned(),
        checkout.clone(),
    );
    root_run.launch_id = Some(root_launch.clone());
    root_run.agent_id = Some(root_session.clone());
    root_run.agent_name = Some("bold-pillar".to_owned());
    root_run.transcript_path = Some("/tmp/root.jsonl".to_owned());
    root_run.workflow_step = Some(pin_rest.clone());
    crate::harness::run::create(&state, &root_run).unwrap();

    append_at(
        EventEnvelope::agent_launched(
            state.workspace_id.clone(),
            "test-session",
            &root_kind,
            AgentLaunchPayload {
                agent_id: root_session.clone(),
                launch_id: Some(root_launch.clone()),
                system_prompt_digest: None,
                agent_name: "bold-pillar".to_owned(),
                agent_name_explicit: false,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: Some(root_run.run_id.clone()),
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(checkout.display().to_string()),
                worktree_branch: None,
                prompt: Some("sweep".to_owned()),
                description: None,
            },
        ),
        ts(10),
    );
    let mut reg =
        AgentLifecycleObservation::new(Some(root_session.clone()), LifecycleSignal::Registered);
    reg.launch_id = Some(root_launch.clone());
    reg.transcript_path = Some("/tmp/root.jsonl".to_owned());
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            root_kind.as_str(),
            "SessionStart",
            &reg,
        ),
        ts(12),
    );
    let mut started = AgentLifecycleObservation::new(
        Some(root_session.clone()),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    started.launch_id = Some(root_launch.clone());
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            root_kind.as_str(),
            "UserPromptSubmit",
            &started,
        ),
        ts(15),
    );
    let mut stopped = AgentLifecycleObservation::new(
        Some(root_session.clone()),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    stopped.launch_id = Some(root_launch.clone());
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            root_kind.as_str(),
            "Stop",
            &stopped,
        ),
        ts(60),
    );

    // Live subagent child of root_launch.
    let child_kind = AgentKind::new_unchecked("codex");
    let child_launch = AgentSessionId::from("launch_child_1");
    let child_session = AgentSessionId::from("sess-child-1");
    let mut child_run = RunRecord::new(
        state.workspace_id.clone(),
        child_kind.clone(),
        crate::agents::PermissionMode::Auto,
        "Run the full gate on HEAD.".to_owned(),
        checkout.clone(),
    );
    child_run.launch_id = Some(child_launch.clone());
    child_run.agent_id = Some(child_session.clone());
    child_run.agent_name = Some("simple-cable".to_owned());
    child_run.transcript_path = Some("/tmp/child.jsonl".to_owned());
    child_run.subagent = true;
    child_run.started_at = ts(55);
    crate::harness::run::create(&state, &child_run).unwrap();

    let child_params = LaunchParams {
        parent_agent_id: Some(root_launch.clone()),
        parent_agent_kind: Some(root_kind.clone()),
        launch_depth: Some(1),
        profile: Some("gatekeeper".to_owned()),
        profile_scope: Some(crate::config::effective::ProfileScope::Subagents),
        ..Default::default()
    };
    append_at(
        EventEnvelope::agent_launched(
            state.workspace_id.clone(),
            "test-session",
            &child_kind,
            AgentLaunchPayload {
                agent_id: child_session.clone(),
                launch_id: Some(child_launch.clone()),
                system_prompt_digest: None,
                agent_name: "simple-cable".to_owned(),
                agent_name_explicit: false,
                launch: child_params,
                state: AgentLaunchState::Bound,
                run_id: Some(child_run.run_id.clone()),
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(checkout.display().to_string()),
                worktree_branch: None,
                prompt: Some("Run the full gate on HEAD.".to_owned()),
                description: Some("Run the full gate on HEAD.".to_owned()),
            },
        ),
        ts(56),
    );
    let mut child_turn = AgentLifecycleObservation::new(
        Some(child_session.clone()),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    child_turn.launch_id = Some(child_launch.clone());
    child_turn.transcript_path = Some("/tmp/child.jsonl".to_owned());
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            child_kind.as_str(),
            "UserPromptSubmit",
            &child_turn,
        ),
        ts(58),
    );
    // Activity heartbeat advances child's last_activity to ts(95).
    crate::agent_activity::touch(
        &runtime,
        child_kind.as_str(),
        child_session.as_str(),
        crate::agent_activity::ToolRun::Reset,
        true,
        ts(95),
    )
    .unwrap();

    // Ended child of root_launch: must be excluded from at_timeout.children.
    let ended_child_session = AgentSessionId::from("sess-child-ended");
    let ended_params = LaunchParams {
        parent_agent_id: Some(root_launch.clone()),
        parent_agent_kind: Some(root_kind.clone()),
        launch_depth: Some(1),
        ..Default::default()
    };
    append_at(
        EventEnvelope::agent_launched(
            state.workspace_id.clone(),
            "test-session",
            &child_kind,
            AgentLaunchPayload {
                agent_id: ended_child_session.clone(),
                launch_id: Some("launch_child_ended".into()),
                system_prompt_digest: None,
                agent_name: "old-child".to_owned(),
                agent_name_explicit: false,
                launch: ended_params,
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(checkout.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ),
        ts(20),
    );
    let ended_obs =
        AgentLifecycleObservation::new(Some(ended_child_session.clone()), LifecycleSignal::Ended);
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            child_kind.as_str(),
            "SessionEnd",
            &ended_obs,
        ),
        ts(40),
    );

    let settle = room.step_facts(BlockName::Agent, &pin_rest, false);
    assert_eq!(settle.at_timeout, None);
    let agent = settle.agent.expect("agent facts present");
    assert_eq!(agent.handle.as_deref(), Some("@bold-pillar"));
    assert_eq!(agent.provider, "antigravity");
    assert_eq!(agent.session.as_deref(), Some("sess-root-1"));
    assert_eq!(agent.run.as_deref(), Some(root_run.run_id.as_str()));
    assert_eq!(agent.transcript.as_deref(), Some("/tmp/root.jsonl"));

    let timed_out = room.step_facts(BlockName::Agent, &pin_rest, true);
    let snap = timed_out.at_timeout.expect("timeout snapshot present");
    assert_eq!(snap.agent.state, TimeoutAgentState::AtRest);
    assert_eq!(snap.agent.since, Some(ts(60)));
    assert_eq!(snap.agent.last_activity, Some(ts(60)));
    assert_eq!(snap.agent.ask, None);
    assert_eq!(snap.children.len(), 1, "{:#?}", snap.children);
    let kid = &snap.children[0];
    assert_eq!(kid.handle.as_deref(), Some("@simple-cable"));
    assert_eq!(kid.kind, TimeoutChildKind::Subagent);
    assert_eq!(kid.profile.as_deref(), Some("gatekeeper"));
    assert_eq!(kid.provider, "codex");
    assert_eq!(kid.session.as_deref(), Some("sess-child-1"));
    assert_eq!(kid.run.as_deref(), Some(child_run.run_id.as_str()));
    assert_eq!(kid.transcript.as_deref(), Some("/tmp/child.jsonl"));
    assert_eq!(kid.started, Some(ts(55)));
    assert_eq!(kid.state, TimeoutAgentState::MidTurn);
    assert_eq!(kid.last_activity, Some(ts(95)));
    assert_eq!(kid.task.as_deref(), Some("Run the full gate on HEAD."));
    assert_eq!(kid.stop, TimeoutChildStop::WithParent);

    // 3) Mid-turn and AskingUser states on a second agent step.
    let ask_kind = AgentKind::new_unchecked("claude");
    let ask_launch = AgentSessionId::from("launch_ask_1");
    let ask_session = AgentSessionId::from("sess-ask-1");
    let pin_ask = Pin {
        run: wf_id.clone(),
        step: 3,
        attempt: 1,
    };
    let mut ask_run = RunRecord::new(
        state.workspace_id.clone(),
        ask_kind.clone(),
        crate::agents::PermissionMode::Auto,
        "ask".to_owned(),
        checkout.clone(),
    );
    ask_run.launch_id = Some(ask_launch.clone());
    ask_run.agent_id = Some(ask_session.clone());
    ask_run.agent_name = Some("calm-oak".to_owned());
    ask_run.workflow_step = Some(pin_ask.clone());
    crate::harness::run::create(&state, &ask_run).unwrap();

    append_at(
        EventEnvelope::agent_launched(
            state.workspace_id.clone(),
            "test-session",
            &ask_kind,
            AgentLaunchPayload {
                agent_id: ask_session.clone(),
                launch_id: Some(ask_launch.clone()),
                system_prompt_digest: None,
                agent_name: "calm-oak".to_owned(),
                agent_name_explicit: false,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: Some(ask_run.run_id.clone()),
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(checkout.display().to_string()),
                worktree_branch: None,
                prompt: Some("ask".to_owned()),
                description: None,
            },
        ),
        ts(100),
    );
    let mut ask_start = AgentLifecycleObservation::new(
        Some(ask_session.clone()),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    ask_start.launch_id = Some(ask_launch.clone());
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            ask_kind.as_str(),
            "UserPromptSubmit",
            &ask_start,
        ),
        ts(105),
    );
    let mid = room
        .step_facts(BlockName::Agent, &pin_ask, true)
        .at_timeout
        .unwrap();
    assert_eq!(mid.agent.state, TimeoutAgentState::MidTurn);
    assert_eq!(mid.agent.since, Some(ts(105)));

    let mut asking = AgentLifecycleObservation::new(
        Some(ask_session.clone()),
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Question,
            ask_id: Some(AskId::new()),
            detail: Some("Ship now?".to_owned()),
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    asking.launch_id = Some(ask_launch.clone());
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            ask_kind.as_str(),
            "AskUserQuestion",
            &asking,
        ),
        ts(120),
    );
    let waiting = room
        .step_facts(BlockName::Agent, &pin_ask, true)
        .at_timeout
        .unwrap();
    assert_eq!(waiting.agent.state, TimeoutAgentState::AskingUser);
    assert_eq!(waiting.agent.since, Some(ts(120)));
    assert_eq!(waiting.agent.ask.as_deref(), Some("Ship now?"));

    // 4) Provisional launch row -> state Unknown, session None (never provisional),
    // and never pairs a stale transcript_path from another session.
    let prov_launch = AgentSessionId::from("launch_provisional_1");
    let pin_prov = Pin {
        run: wf_id.clone(),
        step: 4,
        attempt: 1,
    };
    let mut prov_run = RunRecord::new(
        state.workspace_id.clone(),
        ask_kind.clone(),
        crate::agents::PermissionMode::Auto,
        "prov".to_owned(),
        checkout.clone(),
    );
    prov_run.launch_id = Some(prov_launch.clone());
    prov_run.agent_id = Some(prov_launch.clone());
    prov_run.agent_name = Some("shy-pine".to_owned());
    prov_run.transcript_path = Some("/tmp/stale.jsonl".to_owned());
    prov_run.workflow_step = Some(pin_prov.clone());
    crate::harness::run::create(&state, &prov_run).unwrap();

    append_at(
        EventEnvelope::agent_launched(
            state.workspace_id.clone(),
            "test-session",
            &ask_kind,
            AgentLaunchPayload {
                agent_id: prov_launch.clone(),
                launch_id: Some(prov_launch.clone()),
                system_prompt_digest: None,
                agent_name: "shy-pine".to_owned(),
                agent_name_explicit: false,
                launch: LaunchParams::default(),
                state: AgentLaunchState::Bound,
                run_id: Some(prov_run.run_id.clone()),
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(checkout.display().to_string()),
                worktree_branch: None,
                prompt: Some("prov".to_owned()),
                description: None,
            },
        ),
        ts(130),
    );
    let prov = room.step_facts(BlockName::Agent, &pin_prov, true);
    assert_eq!(prov.agent.as_ref().and_then(|a| a.session.as_deref()), None);
    assert_eq!(
        prov.agent.as_ref().and_then(|a| a.transcript.as_deref()),
        None
    );
    assert_eq!(
        prov.at_timeout.as_ref().map(|s| s.agent.state),
        Some(TimeoutAgentState::Unknown)
    );
}

#[test]
fn step_facts_records_team_seats_including_ended_and_non_done_board_stage() {
    use crate::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal};
    use crate::ids::{AgentKind, AgentSessionId};
    use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let dir = tempfile::tempdir().unwrap();
    let (state, _runtime, store, checkout) = test_room_store(dir.path());
    let wf_id = WorkflowRunId::new();
    let room = WorkflowRoom::new(&state, &wf_id);
    let t0 = Timestamp::from_second(1_700_001_000).unwrap();
    let ts = |secs: i64| t0 + jiff::SignedDuration::from_secs(secs);

    let append_at = |mut env: EventEnvelope, at: Timestamp| {
        env.timestamp = at;
        store.append_event(&env).unwrap();
    };
    let launch_seat = |kind: &str,
                       session: &str,
                       launch: &str,
                       name: &str,
                       role: &str,
                       ordinal: u32,
                       at: Timestamp| {
        let params = LaunchParams {
            team: Some("spot".to_owned()),
            role: Some(role.to_owned()),
            launch_ordinal: Some(ordinal),
            ..Default::default()
        };
        append_at(
            EventEnvelope::agent_launched(
                state.workspace_id.clone(),
                "test-session",
                &AgentKind::new_unchecked(kind),
                AgentLaunchPayload {
                    agent_id: AgentSessionId::from(session),
                    launch_id: Some(AgentSessionId::from(launch)),
                    system_prompt_digest: None,
                    agent_name: name.to_owned(),
                    agent_name_explicit: false,
                    launch: params,
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(checkout.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ),
            at,
        );
    };

    // Earlier sequential cohort in the same lane/team BEFORE step_opened (ts(50)): excluded!
    launch_seat(
        "claude",
        "sess-old",
        "launch_old",
        "old-lead",
        "coder",
        0,
        ts(10),
    );
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            "claude",
            "SessionEnd",
            &AgentLifecycleObservation::new(
                Some(AgentSessionId::from("sess-old")),
                LifecycleSignal::Ended,
            ),
        ),
        ts(20),
    );

    // Current cohort started at/after step_opened = ts(50).
    let step_opened = ts(50);
    let pin = Pin {
        run: wf_id.clone(),
        step: 5,
        attempt: 1,
    };
    let mut leader_run = RunRecord::new(
        state.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        "build".to_owned(),
        checkout.clone(),
    );
    leader_run.started_at = step_opened;
    leader_run.lifecycle = RunLifecycle::Session;
    leader_run.launch_id = Some("launch_lead".into());
    leader_run.agent_id = Some("sess-lead".into());
    leader_run.agent_name = Some("glad-hazel".to_owned());
    leader_run.workflow_step = Some(pin.clone());
    crate::harness::run::create(&state, &leader_run).unwrap();

    launch_seat(
        "claude",
        "sess-lead",
        "launch_lead",
        "glad-hazel",
        "coder",
        0,
        ts(55),
    );
    launch_seat(
        "codex",
        "sess-rev",
        "launch_rev",
        "steady-quill",
        "reviewer",
        1,
        ts(56),
    );
    // End the reviewer seat before settle: must STILL appear in seats!
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            "codex",
            "SessionEnd",
            &AgentLifecycleObservation::new(
                Some(AgentSessionId::from("sess-rev")),
                LifecycleSignal::Ended,
            ),
        ),
        ts(80),
    );

    // Board is at a non-Done stage ("Build").
    let board = crate::harness::scratch::board_path(&checkout);
    std::fs::create_dir_all(board.parent().unwrap()).unwrap();
    std::fs::write(&board, "# Board\n\nStage: Build (@coder)\n").unwrap();

    // WorkflowRoom::board still returns None for non-Done stage.
    assert_eq!(room.board(&pin), None);

    let facts = room.step_facts(BlockName::Team, &pin, false);
    assert_eq!(facts.board.as_deref(), Some("Build"));
    assert_eq!(
        facts.agent.as_ref().and_then(|a| a.handle.as_deref()),
        Some("@glad-hazel")
    );
    assert_eq!(facts.seats.len(), 2, "{:#?}", facts.seats);
    assert!(facts.seats[0].leader);
    assert_eq!(facts.seats[0].handle.as_deref(), Some("@glad-hazel"));
    assert_eq!(facts.seats[0].name.as_deref(), Some("glad-hazel"));
    assert_eq!(facts.seats[0].role.as_deref(), Some("coder"));
    assert_eq!(facts.seats[0].provider, "claude");
    assert_eq!(facts.seats[0].session.as_deref(), Some("sess-lead"));
    assert_eq!(
        facts.seats[0].run.as_deref(),
        Some(leader_run.run_id.as_str())
    );
    assert!(!facts.seats[1].leader);
    assert_eq!(facts.seats[1].handle.as_deref(), Some("@steady-quill"));
    assert_eq!(facts.seats[1].name.as_deref(), Some("steady-quill"));
    assert_eq!(facts.seats[1].role.as_deref(), Some("reviewer"));
    assert_eq!(facts.seats[1].provider, "codex");
    assert_eq!(facts.seats[1].session.as_deref(), Some("sess-rev"));
    assert_eq!(facts.seats[1].run, None);
}

#[test]
fn workflow_start_can_resume_reflects_live_work() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _runtime, _store, checkout) = test_room_store(dir.path());
    let mut record = Record::sample(WorkflowRunId::new(), &checkout);

    // Running -> false.
    assert!(!crate::launcher::workflow_start::can_resume(
        &state, &record
    ));

    // Ended failed with no live launches/commands -> true.
    record.ended = Some(crate::store::workflow_run::Ended {
        ending: Ending::Failed {
            reason: "boom".to_owned(),
            step: Some(1),
            failure: None,
            launch_refused: false,
        },
        at: Timestamp::now(),
        open: Vec::new(),
    });
    assert!(crate::launcher::workflow_start::can_resume(&state, &record));

    // Ended done -> false.
    record.ended.as_mut().unwrap().ending = Ending::Done {
        result: serde_json::json!(1),
    };
    assert!(!crate::launcher::workflow_start::can_resume(
        &state, &record
    ));
}

#[test]
fn step_facts_team_timeout_takes_asking_seat_while_keeping_leader_identity() {
    use crate::agents::{AgentLifecycleObservation, AskKind, LaunchParams, LifecycleSignal};
    use crate::ids::{AgentKind, AgentSessionId, AskId};
    use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};
    use crate::store::workflow_run::TimeoutAgentState;

    let dir = tempfile::tempdir().unwrap();
    let (state, _runtime, store, checkout) = test_room_store(dir.path());
    let wf_id = WorkflowRunId::new();
    let room = WorkflowRoom::new(&state, &wf_id);
    let t0 = Timestamp::from_second(1_700_002_000).unwrap();
    let ts = |secs: i64| t0 + jiff::SignedDuration::from_secs(secs);

    let append_at = |mut env: EventEnvelope, at: Timestamp| {
        env.timestamp = at;
        store.append_event(&env).unwrap();
    };
    let pin = Pin {
        run: wf_id.clone(),
        step: 2,
        attempt: 1,
    };
    let mut leader_run = RunRecord::new(
        state.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        "build".to_owned(),
        checkout.clone(),
    );
    leader_run.started_at = ts(50);
    leader_run.lifecycle = RunLifecycle::Session;
    leader_run.launch_id = Some("launch_lead".into());
    leader_run.agent_id = Some("sess-lead".into());
    leader_run.agent_name = Some("glad-hazel".to_owned());
    leader_run.workflow_step = Some(pin.clone());
    crate::harness::run::create(&state, &leader_run).unwrap();

    for (kind, sid, lid, name, role, ord, at) in [
        (
            "claude",
            "sess-lead",
            "launch_lead",
            "glad-hazel",
            "coder",
            0,
            ts(55),
        ),
        (
            "codex",
            "sess-rev",
            "launch_rev",
            "steady-quill",
            "reviewer",
            1,
            ts(56),
        ),
    ] {
        append_at(
            EventEnvelope::agent_launched(
                state.workspace_id.clone(),
                "test-session",
                &AgentKind::new_unchecked(kind),
                AgentLaunchPayload {
                    agent_id: AgentSessionId::from(sid),
                    launch_id: Some(AgentSessionId::from(lid)),
                    system_prompt_digest: None,
                    agent_name: name.to_owned(),
                    agent_name_explicit: false,
                    launch: LaunchParams {
                        team: Some("spot".to_owned()),
                        role: Some(role.to_owned()),
                        launch_ordinal: Some(ord),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(checkout.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ),
            at,
        );
    }
    // Leader finished its turn (at rest).
    let mut lead_end = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-lead")),
        LifecycleSignal::TurnEnded {
            turn_id: None,
            errored: false,
            parked_on_background: false,
        },
    );
    lead_end.launch_id = Some(AgentSessionId::from("launch_lead"));
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            "claude",
            "Stop",
            &lead_end,
        ),
        ts(60),
    );
    // Reviewer seat is asking the user.
    let mut rev_ask = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-rev")),
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Question,
            ask_id: Some(AskId::new()),
            detail: Some("Keep existing migration?".to_owned()),
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    rev_ask.launch_id = Some(AgentSessionId::from("launch_rev"));
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            "codex",
            "AskUserQuestion",
            &rev_ask,
        ),
        ts(75),
    );

    let facts = room.step_facts(BlockName::Team, &pin, true);
    assert_eq!(
        facts.agent.as_ref().and_then(|a| a.handle.as_deref()),
        Some("@glad-hazel"),
        "leader stays step identity"
    );
    let snap = facts.at_timeout.expect("timeout snapshot");
    assert_eq!(snap.agent.handle.as_deref(), Some("@steady-quill"));
    assert_eq!(snap.agent.provider.as_deref(), Some("codex"));
    assert_eq!(snap.agent.state, TimeoutAgentState::AskingUser);
    assert_eq!(snap.agent.since, Some(ts(75)));
    assert_eq!(snap.agent.ask.as_deref(), Some("Keep existing migration?"));

    // Once the asking seat ends, `StepAgents::asking` no longer selects it and the snapshot
    // falls back to the at-rest leader.
    let mut rev_end = AgentLifecycleObservation::new(
        Some(AgentSessionId::from("sess-rev")),
        LifecycleSignal::Ended,
    );
    rev_end.launch_id = Some(AgentSessionId::from("launch_rev"));
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            "codex",
            "SessionEnd",
            &rev_end,
        ),
        ts(80),
    );
    let after_end = room
        .step_facts(BlockName::Team, &pin, true)
        .at_timeout
        .expect("timeout snapshot after asking seat ended");
    assert_eq!(after_end.agent.handle.as_deref(), Some("@glad-hazel"));
    assert_eq!(after_end.agent.provider.as_deref(), Some("claude"));
    assert_eq!(after_end.agent.state, TimeoutAgentState::AtRest);
    assert_eq!(after_end.agent.since, Some(ts(60)));
    assert_eq!(after_end.agent.ask, None);
}

#[test]
fn step_facts_team_restart_excludes_earlier_attempts_ended_seats() {
    use crate::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal};
    use crate::ids::{AgentKind, AgentSessionId};
    use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let dir = tempfile::tempdir().unwrap();
    let (state, _runtime, store, checkout) = test_room_store(dir.path());
    let wf_id = WorkflowRunId::new();
    let room = WorkflowRoom::new(&state, &wf_id);
    let t0 = Timestamp::from_second(1_700_003_000).unwrap();
    let ts = |secs: i64| t0 + jiff::SignedDuration::from_secs(secs);

    let append_at = |mut env: EventEnvelope, at: Timestamp| {
        env.timestamp = at;
        store.append_event(&env).unwrap();
    };
    let launch_seat =
        |kind: &str, sid: &str, lid: &str, name: &str, role: &str, ord: u32, at: Timestamp| {
            append_at(
                EventEnvelope::agent_launched(
                    state.workspace_id.clone(),
                    "test-session",
                    &AgentKind::new_unchecked(kind),
                    AgentLaunchPayload {
                        agent_id: AgentSessionId::from(sid),
                        launch_id: Some(AgentSessionId::from(lid)),
                        system_prompt_digest: None,
                        agent_name: name.to_owned(),
                        agent_name_explicit: false,
                        launch: LaunchParams {
                            team: Some("spot".to_owned()),
                            role: Some(role.to_owned()),
                            launch_ordinal: Some(ord),
                            ..Default::default()
                        },
                        state: AgentLaunchState::Bound,
                        run_id: None,
                        pane_id: None,
                        runtime_owner: None,
                        worktree_path: Some(checkout.display().to_string()),
                        worktree_branch: None,
                        prompt: None,
                        description: None,
                    },
                ),
                at,
            );
        };

    // Step opened at ts(10). Attempt 1 launched at ts(15) and died at ts(40).
    let _step_opened = ts(10);
    launch_seat(
        "claude",
        "sess-a1-lead",
        "launch_a1_lead",
        "old-lead",
        "coder",
        0,
        ts(15),
    );
    launch_seat(
        "codex",
        "sess-a1-rev",
        "launch_a1_rev",
        "old-rev",
        "reviewer",
        1,
        ts(16),
    );
    for (kind, sid) in [("claude", "sess-a1-lead"), ("codex", "sess-a1-rev")] {
        append_at(
            EventEnvelope::agent_lifecycle(
                state.workspace_id.clone(),
                "test-session".to_owned(),
                kind,
                "SessionEnd",
                &AgentLifecycleObservation::new(
                    Some(AgentSessionId::from(sid)),
                    LifecycleSignal::Ended,
                ),
            ),
            ts(40),
        );
    }

    // Attempt 2 restarted at ts(100) while step_opened stayed ts(10).
    let pin2 = Pin {
        run: wf_id.clone(),
        step: 5,
        attempt: 2,
    };
    let mut run2 = RunRecord::new(
        state.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        "build".to_owned(),
        checkout.clone(),
    );
    run2.started_at = ts(100);
    run2.lifecycle = RunLifecycle::Session;
    run2.launch_id = Some("launch_a2_lead".into());
    run2.agent_id = Some("sess-a2-lead".into());
    run2.agent_name = Some("new-lead".to_owned());
    run2.workflow_step = Some(pin2.clone());
    crate::harness::run::create(&state, &run2).unwrap();

    launch_seat(
        "claude",
        "sess-a2-lead",
        "launch_a2_lead",
        "new-lead",
        "coder",
        0,
        ts(102),
    );
    launch_seat(
        "codex",
        "sess-a2-rev",
        "launch_a2_rev",
        "new-rev",
        "reviewer",
        1,
        ts(103),
    );

    let facts = room.step_facts(BlockName::Team, &pin2, false);
    let names: Vec<_> = facts
        .seats
        .iter()
        .filter_map(|seat| seat.name.as_deref())
        .collect();
    assert_eq!(
        names,
        vec!["new-lead", "new-rev"],
        "attempt 1 seats started before leader_run.started_at must be excluded: {:#?}",
        facts.seats
    );
}

#[test]
fn step_facts_returns_no_snapshot_when_run_list_errors() {
    let dir = tempfile::tempdir().unwrap();
    let (state, _runtime, _store, _checkout) = test_room_store(dir.path());
    let wf_id = WorkflowRunId::new();
    let room = WorkflowRoom::new(&state, &wf_id);

    // Replace owned/runs with a regular file so `harness::run::list` fails with an I/O error.
    let runs_dir = &state.runs_dir;
    let _ = std::fs::remove_dir_all(runs_dir);
    std::fs::create_dir_all(runs_dir.parent().unwrap()).unwrap();
    std::fs::write(runs_dir, b"not-a-dir").unwrap();

    let pin = Pin {
        run: wf_id,
        step: 1,
        attempt: 1,
    };
    let facts = room.step_facts(BlockName::Agent, &pin, true);
    assert_eq!(
        facts.at_timeout, None,
        "run::list error must store no snapshot, never NotRegistered"
    );
}

#[test]
fn seats_reads_headroom_from_final_kind_base_under_harness_pin() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        home.join("agents/claude.md"),
        "---\ndescription: Claude base\nheadroom: 5h.left>=10\ntools: [Read]\n---\nClaude base.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("agents/codex.md"),
        "---\ndescription: Codex base\nheadroom: 5h.left>=60\ntools: [Read]\n---\nCodex base.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("agents/reviewer.md"),
        "---\ndescription: Reviewer\nharness: claude\ntools: [Read]\n---\nReview.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
    let effective = crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();

    // Without a pin, `reviewer` inherits `claude` base's headroom.
    let unpinned = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Agent,
        &serde_json::json!({ "profile": "reviewer", "prompt": "check" }),
        &StepScope::Doorway,
    )
    .unwrap();
    assert_eq!(unpinned.len(), 1);
    assert_eq!(unpinned[0].kind.as_str(), "claude");
    assert_eq!(
        unpinned[0].headroom,
        Some(("reviewer".to_owned(), "5h.left>=10".to_owned()))
    );

    // Pinning onto `codex` reads `codex` base's headroom instead of `claude`'s.
    let pinned = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Agent,
        &serde_json::json!({
            "profile": "reviewer",
            "harness": "codex",
            "model": "gpt-5.4",
            "prompt": "check",
        }),
        &StepScope::Doorway,
    )
    .unwrap();
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].kind.as_str(), "codex");
    assert_eq!(
        pinned[0].headroom,
        Some(("reviewer".to_owned(), "5h.left>=60".to_owned()))
    );

    // Bare harness seat reads that harness base's headroom.
    let bare = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Agent,
        &serde_json::json!({ "profile": "codex", "prompt": "check" }),
        &StepScope::Doorway,
    )
    .unwrap();
    assert_eq!(bare.len(), 1);
    assert_eq!(bare[0].kind.as_str(), "codex");
    assert_eq!(
        bare[0].headroom,
        Some(("codex".to_owned(), "5h.left>=60".to_owned()))
    );
}

#[test]
fn seats_and_layout_launch_route_model_effort_and_harness_and_refuse_retired_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let project = tmp.path().join("project");
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        home.join("agents/claude.md"),
        "---\ndescription: claude base\nheadroom: 5h.left>=10\n---\nclaude\n",
    )
    .unwrap();
    std::fs::write(
        home.join("agents/codex.md"),
        "---\ndescription: codex base\nheadroom: 5h.left>=60\n---\ncodex\n",
    )
    .unwrap();
    std::fs::write(
        home.join("agents/reviewer.md"),
        "---\ndescription: reviewer\nharness: claude\ntools: [Read]\n---\nreview\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
    let effective = crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();

    // Model-only switch moves `reviewer` from Claude to Codex and checks Codex base headroom.
    let by_model = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Agent,
        &serde_json::json!({ "profile": "reviewer", "model": "gpt-5", "prompt": "check" }),
        &StepScope::Doorway,
    )
    .expect("model-switched seat resolves");
    assert_eq!(by_model[0].kind.as_str(), "codex");
    assert_eq!(
        by_model[0].headroom,
        Some(("reviewer".to_owned(), "5h.left>=60".to_owned()))
    );

    let incompatible = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Agent,
        &serde_json::json!({
            "profile": "reviewer",
            "model": "opus",
            "harness": "codex",
            "prompt": "check"
        }),
        &StepScope::Doorway,
    )
    .err()
    .expect("codex cannot run opus");
    let incompatible_msg = format!("{incompatible:#}");
    assert!(
        incompatible_msg.contains("codex") && incompatible_msg.contains("opus"),
        "{incompatible_msg}"
    );

    let launched = layout_launch(
        BlockName::Agent,
        &serde_json::json!({
            "profile": "reviewer",
            "model": "opus",
            "effort": "high",
            "harness": "pi",
            "prompt": "check"
        }),
        &project,
        &StepScope::Doorway,
    )
    .expect("layout_launch accepts model/effort/harness");
    let crate::launcher::LayoutAsk::Fresh { seat, .. } = &launched.ask else {
        panic!("expected fresh ask");
    };
    assert_eq!(seat.harness.map(crate::agents::Runtime::name), Some("pi"));
    assert_eq!(seat.model.as_deref(), Some("opus"));
    assert_eq!(seat.effort.as_deref(), Some("high"));

    let team_launched = layout_launch(
        BlockName::Team,
        &serde_json::json!({
            "team": "forge",
            "worktree": "feat",
            "prompt": "ship",
        }),
        &project,
        &StepScope::Doorway,
    )
    .expect("layout_launch builds team SeatRequest");
    let crate::launcher::LayoutAsk::Fresh { seat, .. } = &team_launched.ask else {
        panic!("expected fresh ask for workflow team");
    };
    assert_eq!(
        *seat,
        crate::harness::seat::SeatRequest::for_profile("forge")
    );

    let tier_err = layout_launch(
        BlockName::Agent,
        &serde_json::json!({
            "profile": "reviewer",
            "model": " senior ",
            "prompt": "check"
        }),
        &project,
        &StepScope::Doorway,
    )
    .err()
    .expect("tier name in workflow model must refuse at request build");
    assert!(tier_err.contains("use `--tier senior`"), "{tier_err}");

    let droid_err = layout_launch(
        BlockName::Agent,
        &serde_json::json!({
            "profile": "reviewer",
            "harness": "droid",
            "model": "senior",
            "prompt": "check"
        }),
        &project,
        &StepScope::Doorway,
    )
    .err()
    .expect("no-model harness with tier name in model must refuse on harness first");
    assert!(droid_err.contains("droid"), "{droid_err}");

    // Retired `agent` field refuses naming `harness` and `model`.
    let retired = layout_launch(
        BlockName::Agent,
        &serde_json::json!({ "profile": "reviewer", "agent": "codex", "prompt": "check" }),
        &project,
        &StepScope::Doorway,
    )
    .err()
    .expect("retired agent field must refuse");
    assert!(
        retired.contains("harness") && retired.contains("model"),
        "{retired}"
    );
}

#[test]
fn home_workflow_team_call_isolates_from_repo_while_repo_workflow_prefers_repo() {
    if crate::harness::schedule::test_homes::reexec_with_private_homes(
        "launcher::workflow_host::tests::home_workflow_team_call_isolates_from_repo_while_repo_workflow_prefers_repo",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (state, _runtime, _store, project) = test_room_store(dir.path());
    let home = crate::disk::paths::rimz_home();
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::create_dir_all(home.join("teams")).unwrap();
    std::fs::create_dir_all(home.join("workflows/ship")).unwrap();
    std::fs::create_dir_all(project.join(".rimz/teams")).unwrap();
    std::fs::create_dir_all(project.join(".rimz/workflows/repo_ship")).unwrap();
    std::fs::write(
        home.join("agents/claude_dev.md"),
        "---\ndescription: Claude dev\nharness: claude\n---\nClaude dev.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("agents/codex_dev.md"),
        "---\ndescription: Codex dev\nharness: codex\n---\nCodex dev.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("teams/forge.md"),
        "---\ndescription: Home forge\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: claude_dev\n    owns: [Build]\n  - role: helper\n    profile: claude_dev\n---\nHome forge.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("workflows/ship/workflow.js"),
        "export default async function () {}\n",
    )
    .unwrap();
    std::fs::write(
        project.join(".rimz/teams/forge.md"),
        "---\ndescription: Repo forge\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: codex_dev\n    owns: [Build]\n  - role: helper\n    profile: codex_dev\n---\nRepo forge.\n",
    )
    .unwrap();
    std::fs::write(
        project.join(".rimz/workflows/repo_ship/workflow.js"),
        "export default async function () {}\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(&project, &home).unwrap();

    let machine = crate::config::MachineConfig::load().unwrap();
    assert!(
        machine.notices.definition_errors.is_empty(),
        "{:?}",
        machine.notices.definition_errors
    );
    let effective = crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();
    let call = serde_json::json!({
        "team": "forge",
        "worktree": "feat",
        "prompt": "build it",
    });

    let home_scope = machine_scope("ship");
    let repo_wf_scope = repo_scope("repo_ship");

    let home_seats =
        resolve_call_seats(&effective, &machine, BlockName::Team, &call, &home_scope).unwrap();
    assert!(
        home_seats.iter().all(|seat| seat.kind.as_str() == "claude"),
        "home workflow team() must resolve home forge (claude), got: {:?}",
        home_seats
            .iter()
            .map(|seat| seat.kind.as_str())
            .collect::<Vec<_>>()
    );

    let repo_seats =
        resolve_call_seats(&effective, &machine, BlockName::Team, &call, &repo_wf_scope).unwrap();
    assert!(
        repo_seats.iter().all(|seat| seat.kind.as_str() == "codex"),
        "repo workflow team() must resolve repo forge (codex), got: {:?}",
        repo_seats
            .iter()
            .map(|seat| seat.kind.as_str())
            .collect::<Vec<_>>()
    );

    let wf_id = WorkflowRunId::new();
    let wf_paths = state.workflow_run(&wf_id);
    std::fs::create_dir_all(&wf_paths.home).unwrap();
    let wf_record = Record::sample(wf_id.clone(), &project);
    std::fs::write(&wf_paths.record, serde_json::to_vec(&wf_record).unwrap()).unwrap();
    let room = WorkflowRoom::new(&state, &wf_id);

    let pin = Pin {
        run: wf_id,
        step: 1,
        attempt: 1,
    };
    let home_req = room
        .build_open_request_for_test(BlockName::Team, &call, &project, &pin, false, &home_scope)
        .unwrap();
    assert_eq!(home_req.workflow_scope, home_scope);
    let home_resolved = crate::harness::plan::resolve_launch(
        &effective,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        home_req.launch.ask.spec(),
        &crate::config::Selection::new(&machine.tiers),
        step_admission(&home_req.workflow_scope, &effective).unwrap(),
    )
    .unwrap();
    let home_seat_profiles: Vec<_> = home_resolved
        .layout
        .agent_cells()
        .map(|cell| cell.launch.profile.as_deref())
        .collect();
    assert_eq!(
        home_seat_profiles,
        vec![Some("forge.lead"), Some("forge.helper")]
    );
    assert!(std::ptr::eq(
        effective.teams_for_cohort(Some("forge"), home_seat_profiles),
        &effective.machine_teams
    ));

    let repo_req = room
        .build_open_request_for_test(
            BlockName::Team,
            &call,
            &project,
            &pin,
            false,
            &repo_wf_scope,
        )
        .unwrap();
    assert_eq!(repo_req.workflow_scope, repo_wf_scope);
    let repo_resolved = crate::harness::plan::resolve_launch(
        &effective,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        repo_req.launch.ask.spec(),
        &crate::config::Selection::new(&machine.tiers),
        step_admission(&repo_req.workflow_scope, &effective).unwrap(),
    )
    .unwrap();
    let repo_seat_profiles: Vec<_> = repo_resolved
        .layout
        .agent_cells()
        .map(|cell| cell.launch.profile.as_deref())
        .collect();
    assert_eq!(
        repo_seat_profiles,
        vec![Some("~forge.lead"), Some("~forge.helper")]
    );

    std::fs::write(
        project.join(".rimz/teams/forge.md"),
        "---\ndescription: Broken repo forge\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: repo_ghost\n    owns: [Build]\n  - role: helper\n    profile: codex_dev\n---\nBroken repo forge.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(&project, &home).unwrap();
    let broken_effective =
        crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();
    let home_seats_broken = resolve_call_seats(
        &broken_effective,
        &machine,
        BlockName::Team,
        &call,
        &home_scope,
    )
    .unwrap();
    assert!(
        home_seats_broken
            .iter()
            .all(|seat| seat.kind.as_str() == "claude"),
        "home workflow team() must ignore broken repo forge"
    );
    let repo_err = resolve_call_seats(
        &broken_effective,
        &machine,
        BlockName::Team,
        &call,
        &repo_wf_scope,
    )
    .err()
    .expect("repo workflow team() must fail on broken repo forge")
    .to_string();
    assert!(repo_err.contains("repo_ghost"), "{repo_err}");
}

#[test]
fn workflow_team_call_resolves_team_ahead_of_same_named_agent_and_refuses_non_teams() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::create_dir_all(home.join("teams")).unwrap();
    std::fs::create_dir_all(home.join("workflows/ship/agents")).unwrap();
    std::fs::create_dir_all(project.join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(project.join(".rimz/workflows/repo_ship")).unwrap();
    std::fs::write(
        home.join("agents/claude_dev.md"),
        "---\ndescription: Claude dev\nharness: claude\n---\nClaude dev.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("teams/forge.md"),
        "---\ndescription: Home forge\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: claude_dev\n    owns: [Build]\n  - role: helper\n    profile: claude_dev\n---\nHome forge.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("workflows/ship/workflow.js"),
        "export default async function () {}\n",
    )
    .unwrap();
    std::fs::write(
        home.join("workflows/ship/agents/forge.md"),
        "---\ndescription: Embedded forge agent\nharness: codex\n---\nEmbedded forge.\n",
    )
    .unwrap();
    std::fs::write(
        project.join(".rimz/agents/forge.md"),
        "---\ndescription: Repo forge agent\nharness: codex\n---\nRepo forge.\n",
    )
    .unwrap();
    std::fs::write(
        project.join(".rimz/agents/solo.md"),
        "---\ndescription: Repo solo agent\nharness: claude\n---\nRepo solo.\n",
    )
    .unwrap();
    std::fs::write(
        project.join(".rimz/workflows/repo_ship/workflow.js"),
        "export default async function () {}\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(&project, &home).unwrap();

    let machine =
        crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
    assert!(
        machine.notices.definition_errors.is_empty(),
        "{:?}",
        machine.notices.definition_errors
    );
    let effective = crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();
    let forge_call = serde_json::json!({
        "team": "forge",
        "worktree": "feat",
        "prompt": "build it",
    });

    let repo_wf_scope = repo_scope("repo_ship");
    let home_wf_scope = machine_scope("ship");

    let repo_wf_seats = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Team,
        &forge_call,
        &repo_wf_scope,
    )
    .unwrap();
    assert_eq!(
        repo_wf_seats
            .iter()
            .map(|seat| seat.kind.as_str())
            .collect::<Vec<_>>(),
        vec!["claude", "claude"],
        "repo workflow team(forge) must resolve home team forge ahead of repo agent ~forge"
    );

    let home_wf_seats = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Team,
        &forge_call,
        &home_wf_scope,
    )
    .unwrap();
    assert_eq!(
        home_wf_seats
            .iter()
            .map(|seat| seat.kind.as_str())
            .collect::<Vec<_>>(),
        vec!["claude", "claude"],
        "home workflow team(forge) must resolve home team forge ahead of embedded agent ship~forge"
    );

    let solo_err = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Team,
        &serde_json::json!({ "team": "solo", "worktree": "feat", "prompt": "p" }),
        &repo_wf_scope,
    )
    .err()
    .expect("team() call naming solo agent must fail")
    .to_string();
    assert!(solo_err.contains("unknown team `solo`"), "{solo_err}");

    let kind_err = resolve_call_seats(
        &effective,
        &machine,
        BlockName::Team,
        &serde_json::json!({ "team": "claude", "worktree": "feat", "prompt": "p" }),
        &home_wf_scope,
    )
    .err()
    .expect("team() call naming provider kind must fail")
    .to_string();
    assert!(kind_err.contains("unknown team `claude`"), "{kind_err}");
}

#[test]
fn home_workflow_path_helper_isolates_from_repo_while_repo_path_and_doorway_resolve_repo() {
    if crate::harness::schedule::test_homes::reexec_with_private_homes(
        "launcher::workflow_host::tests::home_workflow_path_helper_isolates_from_repo_while_repo_path_and_doorway_resolve_repo",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (state, runtime, _store, project) = test_room_store(dir.path());
    let home = crate::disk::paths::rimz_home();

    write_fixture_file(
        &home,
        "agents/w1_reviewer.md",
        "---\ndescription: Home reviewer\nharness: claude\n---\nHome reviewer.\n",
    );
    write_fixture_file(
        &home,
        "agents/w1_claude_dev.md",
        "---\ndescription: Home claude dev\nharness: claude\n---\nHome claude dev.\n",
    );
    write_fixture_file(
        &home,
        "teams/w1_forge.md",
        "---\ndescription: Home forge\nleader: lead\nstages: [HomeStage]\nroles:\n  - role: lead\n    profile: w1_claude_dev\n    owns: [HomeStage]\n---\nHome forge.\n",
    );
    write_fixture_file(
        &home,
        "workflows/w1_ship/agents/triager.md",
        "---\ndescription: Ship embedded triager\nharness: pi\n---\nShip triager.\n",
    );

    write_fixture_file(
        &project,
        ".rimz/agents/w1_reviewer.md",
        "---\ndescription: Repo reviewer\nharness: codex\n---\nRepo reviewer.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/agents/w1_codex_dev.md",
        "---\ndescription: Repo codex dev\nharness: codex\n---\nRepo codex dev.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/teams/w1_forge.md",
        "---\ndescription: Repo forge\nleader: lead\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: w1_codex_dev\n    owns: [RepoStage]\n---\nRepo forge.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/w1_repo_ship/agents/triager.md",
        "---\ndescription: Repo ship embedded triager\nharness: pi\n---\nRepo ship triager.\n",
    );

    let helper_script = |embedded_ref: &str| {
        let nested_script = serde_json::to_string(
            "export default async function () {\n\
               await agent({ profile: 'w1_reviewer', prompt: 'script-agent' })\n\
               await team({ team: 'w1_forge', worktree: 'w', prompt: 'script-team' })\n\
               return 'script-ok'\n\
             }",
        )
        .unwrap();
        format!(
            "export const meta = {{ name: 'helper', description: 'Helper' }}\n\
             export default async function () {{\n\
               await agent({{ profile: 'w1_reviewer', prompt: 'path-agent' }})\n\
               await team({{ team: 'w1_forge', worktree: 'w', prompt: 'path-team' }})\n\
               let emb = null\n\
               try {{ await agent({{ profile: '{embedded_ref}', prompt: 'emb' }}) }} catch (e) {{ emb = e.reason }}\n\
               await workflow({{ script: {nested_script} }})\n\
               return {{ emb }}\n\
             }}\n"
        )
    };

    write_fixture_file(
        &home,
        "workflows/w1_ship/workflow.js",
        "export const meta = { name: 'w1_ship', description: 'Home ship' }\n\
         export default async function () { return await workflow({ path: './sub/helper.js' }) }\n",
    );
    write_fixture_file(
        &home,
        "workflows/w1_ship/sub/helper.js",
        &helper_script("w1_ship~triager"),
    );

    write_fixture_file(
        &project,
        ".rimz/workflows/w1_repo_ship/workflow.js",
        "export const meta = { name: 'w1_repo_ship', description: 'Repo ship' }\n\
         export default async function () { return await workflow({ path: './sub/helper.js' }) }\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/w1_repo_ship/sub/helper.js",
        &helper_script("w1_repo_ship~triager"),
    );

    write_fixture_file(
        &project,
        "doorway/workflow.js",
        "export const meta = { name: 'doorway', description: 'Doorway' }\n\
         export default async function () {\n\
           let agent_err = null\n\
           try { await agent({ profile: 'w1_reviewer', prompt: 'doorway-agent' }) } catch (e) { agent_err = e.reason }\n\
           let team_err = null\n\
           try { await team({ team: 'w1_forge', worktree: 'w', prompt: 'doorway-team' }) } catch (e) { team_err = e.reason }\n\
           let emb_err = null\n\
           try { await agent({ profile: 'w1_ship~triager', prompt: 'doorway-emb' }) } catch (e) { emb_err = e.reason }\n\
           return { agent_err, team_err, emb_err }\n\
         }\n",
    );

    let run_origin = |origin: crate::store::workflow_run::Origin| {
        run_inspected_origin(&state, &project, origin, true)
    };

    let (home_ungranted_status, home_ungranted_recorded) = run_origin(
        crate::store::workflow_run::Origin::Name("w1_ship".to_owned()),
    );
    let (doorway_ungranted_status, _) = run_origin(crate::store::workflow_run::Origin::Path(
        project.join("doorway"),
    ));

    crate::trust::grant_with_roots(&project, &home).unwrap();

    let (home_granted_status, home_granted_recorded) = run_origin(
        crate::store::workflow_run::Origin::Name("w1_ship".to_owned()),
    );
    let (repo_granted_status, repo_granted_recorded) = run_origin(
        crate::store::workflow_run::Origin::Name("w1_repo_ship".to_owned()),
    );
    let (doorway_granted_status, doorway_granted_recorded) = run_origin(
        crate::store::workflow_run::Origin::Path(project.join("doorway")),
    );

    let machine = crate::config::MachineConfig::load().unwrap();
    let effective = crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();
    let team_reminder_stage = |automation: Option<crate::agents::Automation>,
                               kind: &str,
                               profile: &str| {
        let mut request = crate::harness::launch::ExecRequest::bare_launch(
            crate::ids::AgentKind::new_unchecked(kind),
            Vec::new(),
        );
        request.identity.name = Some("lead".to_owned());
        request.identity.params.team = Some("w1_forge".to_owned());
        request.identity.params.role = Some("lead".to_owned());
        request.identity.params.profile = Some(profile.to_owned());
        request.identity.params.automation = automation;
        request.identity.params.profile_scope =
            Some(crate::config::effective::ProfileScope::Agents);
        let plan =
            crate::harness::launch_plan::compile(crate::harness::launch_plan::LaunchPlanInputs {
                request: &request,
                cwd: &project,
                project_root: &project,
                rimz_bin: Path::new("/bin/rimz"),
                runtime: &runtime,
                state: &state,
                machine: &machine,
                effective: Some(&effective),
                accounts: &machine.accounts,
                isolation: crate::config::Isolation::Host,
                bwrap: None,
                agents: Ok(&crate::store::runtime::AuditRows::default()),
                ambient_env: &std::collections::BTreeMap::new(),
                agent_shell: None,
                recorded_system_prompt_digest: None,
                host_mnt_ns: None,
                host_relay: None,
            })
            .unwrap();
        plan.process().reminder.clone()
    };

    let home_team_stamp = home_granted_recorded
        .iter()
        .find(|(label, _, _)| label == "path-team")
        .and_then(|(_, _, stamp)| stamp.clone());
    let doorway_team_stamp = doorway_granted_recorded
        .iter()
        .find(|(label, _, _)| label == "doorway-team")
        .and_then(|(_, _, stamp)| stamp.clone());
    let repo_team_stamp = repo_granted_recorded
        .iter()
        .find(|(label, _, _)| label == "path-team")
        .and_then(|(_, _, stamp)| stamp.clone());

    let mut problems = Vec::new();
    match &home_ungranted_status.ended {
        Some(Ending::Done { result }) => {
            if !result["emb"]
                .as_str()
                .is_some_and(|reason| reason.contains("w1_ship~triager"))
            {
                problems.push(format!("home ungranted emb refusal missing: {result:#}"));
            }
        }
        other => problems.push(format!(
            "home ungranted path helper must succeed without HeldItemRefusal: {other:?}"
        )),
    }
    let home_ungranted_kinds: Vec<_> = home_ungranted_recorded
        .iter()
        .map(|(label, kinds, _)| (label.as_str(), kinds.clone()))
        .collect();
    if home_ungranted_kinds
        != vec![
            ("path-agent", vec!["claude".to_owned()]),
            ("path-team", vec!["claude".to_owned()]),
            ("script-agent", vec!["claude".to_owned()]),
            ("script-team", vec!["claude".to_owned()]),
        ]
    {
        problems.push(format!(
            "home ungranted path helper kinds wrong: {home_ungranted_kinds:?}"
        ));
    }

    match &doorway_ungranted_status.ended {
        Some(Ending::Done { result }) => {
            if !result["agent_err"]
                .as_str()
                .is_some_and(|reason| reason.contains("rimz trust grant agent:w1_reviewer"))
            {
                problems.push(format!(
                    "doorway ungranted must refuse held repo agent: {result:#}"
                ));
            }
            if !result["team_err"]
                .as_str()
                .is_some_and(|reason| reason.contains("rimz trust grant team:w1_forge"))
            {
                problems.push(format!(
                    "doorway ungranted must refuse held repo team: {result:#}"
                ));
            }
        }
        other => problems.push(format!("doorway ungranted unexpected ending: {other:?}")),
    }

    let home_granted_kinds: Vec<_> = home_granted_recorded
        .iter()
        .map(|(label, kinds, _)| (label.as_str(), kinds.clone()))
        .collect();
    if !matches!(home_granted_status.ended, Some(Ending::Done { .. }))
        || home_granted_kinds
            != vec![
                ("path-agent", vec!["claude".to_owned()]),
                ("path-team", vec!["claude".to_owned()]),
                ("script-agent", vec!["claude".to_owned()]),
                ("script-team", vec!["claude".to_owned()]),
            ]
    {
        problems.push(format!(
            "home granted path helper kinds wrong: status={home_granted_status:?}, kinds={home_granted_kinds:?}"
        ));
    }

    match &repo_granted_status.ended {
        Some(Ending::Done { result }) => {
            if !result["emb"]
                .as_str()
                .is_some_and(|reason| reason.contains("w1_repo_ship~triager"))
            {
                problems.push(format!("repo granted emb refusal missing: {result:#}"));
            }
        }
        other => problems.push(format!("repo granted unexpected ending: {other:?}")),
    }
    let repo_granted_kinds: Vec<_> = repo_granted_recorded
        .iter()
        .map(|(label, kinds, _)| (label.as_str(), kinds.clone()))
        .collect();
    if repo_granted_kinds
        != vec![
            ("path-agent", vec!["codex".to_owned()]),
            ("path-team", vec!["codex".to_owned()]),
            ("script-agent", vec!["codex".to_owned()]),
            ("script-team", vec!["codex".to_owned()]),
        ]
    {
        problems.push(format!(
            "repo granted path helper kinds wrong: {repo_granted_kinds:?}"
        ));
    }

    match &doorway_granted_status.ended {
        Some(Ending::Done { result }) => {
            if !result["agent_err"].is_null()
                || !result["team_err"].is_null()
                || !result["emb_err"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("w1_ship~triager"))
            {
                problems.push(format!("doorway granted result wrong: {result:#}"));
            }
        }
        other => problems.push(format!("doorway granted unexpected ending: {other:?}")),
    }
    let doorway_granted_kinds: Vec<_> = doorway_granted_recorded
        .iter()
        .map(|(label, kinds, _)| (label.as_str(), kinds.clone()))
        .collect();
    if doorway_granted_kinds
        != vec![
            ("doorway-agent", vec!["codex".to_owned()]),
            ("doorway-team", vec!["codex".to_owned()]),
        ]
    {
        problems.push(format!(
            "doorway granted kinds wrong: {doorway_granted_kinds:?}"
        ));
    }

    let home_prompt = team_reminder_stage(home_team_stamp, "claude", "w1_forge.lead");
    if !home_prompt.contains("HomeStage") || home_prompt.contains("RepoStage") {
        problems.push(format!(
            "home path team stamp must select HomeStage in seat_teams: {home_prompt}"
        ));
    }
    let doorway_prompt = team_reminder_stage(doorway_team_stamp, "codex", "~w1_forge.lead");
    if !doorway_prompt.contains("RepoStage") || doorway_prompt.contains("HomeStage") {
        problems.push(format!(
            "doorway path team stamp must select RepoStage in seat_teams: {doorway_prompt}"
        ));
    }
    let repo_prompt = team_reminder_stage(repo_team_stamp, "codex", "~w1_forge.lead");
    if !repo_prompt.contains("RepoStage") || repo_prompt.contains("HomeStage") {
        problems.push(format!(
            "repo path team stamp must select RepoStage in seat_teams: {repo_prompt}"
        ));
    }

    assert!(
        problems.is_empty(),
        "W1 / stamp failures:\n{}",
        problems.join("\n")
    );
}

#[test]
fn step_admission_isolates_machine_owner_claimed_by_repo_and_refuses_held_repo_path_under() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    write_fixture_file(
        &home,
        "agents/reviewer.md",
        "---\ndescription: Home reviewer\nharness: claude\n---\nHome reviewer.\n",
    );
    write_fixture_file(
        &home,
        "agents/triager.md",
        "---\ndescription: Home shared triager\nharness: claude\n---\nHome shared triager.\n",
    );
    write_fixture_file(
        &home,
        "teams/forge.md",
        "---\ndescription: Home forge\nleader: lead\nstages: [HomeStage]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [HomeStage]\n---\nHome forge.\n",
    );
    write_fixture_file(
        &home,
        "workflows/helper/workflow.js",
        "export default async function () { return 'home' }\n",
    );
    write_fixture_file(
        &home,
        "workflows/helper/agents/triager.md",
        "---\ndescription: Home embedded triager\nharness: pi\n---\nHome embedded.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/agents/reviewer.md",
        "---\ndescription: Repo reviewer\nharness: codex\n---\nRepo reviewer.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/teams/forge.md",
        "---\ndescription: Repo forge\nleader: lead\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [RepoStage]\n---\nRepo forge.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/helper/workflow.js",
        "export default async function () { return 'repo' }\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/helper/agents/triager.md",
        "---\ndescription: Repo embedded triager\nharness: codex\n---\nRepo embedded.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/helper/agents/repo_emb.md",
        "---\ndescription: Repo only embedded\nharness: codex\n---\nRepo only.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/repo_only/workflow.js",
        "export default async function () { return 'repo-only' }\n",
    );

    let machine =
        crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
    let held_effective =
        crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();

    let machine_helper = machine_scope("helper");
    assert_eq!(
        step_admission(&machine_helper, &held_effective).unwrap(),
        crate::harness::plan::EmbeddedAdmission::Machine
    );
    let reviewer_call = serde_json::json!({ "profile": "reviewer", "prompt": "p" });
    let team_call = serde_json::json!({ "team": "forge", "worktree": "w", "prompt": "p" });
    let held_machine_agent = resolve_call_seats(
        &held_effective,
        &machine,
        BlockName::Agent,
        &reviewer_call,
        &machine_helper,
    )
    .unwrap();
    assert_eq!(held_machine_agent[0].kind.as_str(), "claude");
    let held_machine_team = resolve_call_seats(
        &held_effective,
        &machine,
        BlockName::Team,
        &team_call,
        &machine_helper,
    )
    .unwrap();
    assert_eq!(held_machine_team[0].kind.as_str(), "claude");

    let repo_path_under = StepScope::PathUnder {
        name: "repo_only".to_owned(),
        tier: WorkflowTier::Repo,
    };
    let held_path_err = step_admission(&repo_path_under, &held_effective)
        .unwrap_err()
        .to_string();
    assert!(
        held_path_err.contains("rimz trust grant workflow:repo_only"),
        "{held_path_err}"
    );

    crate::trust::grant_with_roots(&project, &home).unwrap();
    let granted_effective =
        crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();

    assert_eq!(
        step_admission(&machine_helper, &granted_effective).unwrap(),
        crate::harness::plan::EmbeddedAdmission::Machine
    );
    let granted_machine_agent = resolve_call_seats(
        &granted_effective,
        &machine,
        BlockName::Agent,
        &reviewer_call,
        &machine_helper,
    )
    .unwrap();
    assert_eq!(granted_machine_agent[0].kind.as_str(), "claude");
    let granted_machine_team = resolve_call_seats(
        &granted_effective,
        &machine,
        BlockName::Team,
        &team_call,
        &machine_helper,
    )
    .unwrap();
    assert_eq!(granted_machine_team[0].kind.as_str(), "claude");
    let granted_machine_triager = resolve_call_seats(
        &granted_effective,
        &machine,
        BlockName::Agent,
        &serde_json::json!({ "profile": "triager", "prompt": "p" }),
        &machine_helper,
    )
    .unwrap();
    assert_eq!(granted_machine_triager[0].kind.as_str(), "claude");
    assert!(
        resolve_call_seats(
            &granted_effective,
            &machine,
            BlockName::Agent,
            &serde_json::json!({ "profile": "repo_emb", "prompt": "p" }),
            &machine_helper,
        )
        .is_err()
    );
    assert!(
        resolve_call_seats(
            &granted_effective,
            &machine,
            BlockName::Agent,
            &serde_json::json!({ "profile": "helper~repo_emb", "prompt": "p" }),
            &machine_helper,
        )
        .is_err()
    );

    let booking = serde_json::json!({
        "name": "later",
        "trigger": "at",
        "value": "5m",
        "tool": "agent",
        "arguments": { "profile": "triager", "prompt": "p" },
    });
    assert!(
        refuse_embedded_schedule("helper", WorkflowTier::Machine, &booking, || {
            Ok((granted_effective.clone(), machine.agents.commands.clone()))
        })
        .is_ok()
    );
    assert!(
        refuse_embedded_schedule("helper", WorkflowTier::Repo, &booking, || {
            Ok((granted_effective.clone(), machine.agents.commands.clone()))
        })
        .is_err()
    );

    std::fs::remove_dir_all(project.join(".rimz/workflows/helper")).unwrap();
    let deleted_repo_effective =
        crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();
    assert_eq!(
        step_admission(&repo_scope("helper"), &deleted_repo_effective).unwrap(),
        crate::harness::plan::EmbeddedAdmission::None
    );
}

#[test]
fn machine_workflow_step_reads_home_headroom_and_ignores_repo_headroom() {
    let dir = tempfile::tempdir().unwrap();
    let (state, runtime, _store, project) = test_room_store(dir.path());
    let home = dir.path().join("home");

    write_fixture_file(
        &home,
        "agents/reviewer.md",
        "---\ndescription: Home reviewer\nharness: claude\nheadroom: \"5h.left>=10\"\n---\nHome.\n",
    );
    write_fixture_file(
        &home,
        "teams/forge.md",
        "---\ndescription: Home forge\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [Build]\n---\nHome forge.\n",
    );
    write_fixture_file(
        &home,
        "workflows/home_wf/workflow.js",
        "export default async function () {}\n",
    );
    write_fixture_file(
        &home,
        "workflows/claimed_wf/workflow.js",
        "export default async function () {}\n",
    );

    write_fixture_file(
        &project,
        ".rimz/agents/reviewer.md",
        "---\ndescription: Repo reviewer\nharness: claude\nheadroom: \"5h.left>=90\"\n---\nRepo.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/teams/forge.md",
        "---\ndescription: Repo forge\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [Build]\n---\nRepo forge.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/claimed_wf/workflow.js",
        "export default async function () {}\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/repo_wf/workflow.js",
        "export default async function () {}\n",
    );
    crate::trust::grant_with_roots(&project, &home).unwrap();

    let machine =
        crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
    let effective = crate::config::effective::load_with_roots(&machine, &project, &home).unwrap();
    let agent_call = serde_json::json!({ "profile": "reviewer", "prompt": "check" });
    let team_call = serde_json::json!({ "team": "forge", "worktree": "wt", "prompt": "check" });

    let now = Timestamp::now();
    let key = crate::ids::LoginKey::new(
        crate::ids::AgentKind::new_unchecked("claude"),
        "default".parse::<crate::ids::LoginName>().unwrap(),
    );
    let mut entries = std::collections::BTreeMap::new();
    entries.insert(
        key.into(),
        crate::agents::RateLimitCacheEntry {
            limits: crate::agents::AgentRateLimits {
                windows: vec![crate::agents::RateLimitWindow {
                    used_percentage: Some(70),
                    resets_at: Some(now + jiff::SignedDuration::from_hours(1)),
                    duration_mins: Some(crate::agents::WindowSpan::FiveHour.minutes()),
                    ..crate::agents::RateLimitWindow::default()
                }],
            },
            ..Default::default()
        },
    );
    crate::disk::atomic::write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(&runtime),
        &crate::agents::RateLimitsCache {
            entries,
            ..Default::default()
        },
    )
    .unwrap();

    let facts = crate::launcher::seat_resolver::ResolveFacts::read(
        &runtime, &state, &project, &machine, now,
    );
    let resolve_resolved_seats = |block: BlockName, call: &Value, scope: &StepScope| {
        resolve_call_layout_seats(&effective, &machine, block, call, scope, &project, &facts)
            .unwrap()
            .0
    };

    let machine_scopes = [
        StepScope::PathUnder {
            name: "home_wf".to_owned(),
            tier: WorkflowTier::Machine,
        },
        machine_scope("claimed_wf"),
    ];
    for scope in &machine_scopes {
        let agent_seats =
            resolve_call_seats(&effective, &machine, BlockName::Agent, &agent_call, scope).unwrap();
        assert_eq!(
            agent_seats[0].headroom,
            Some(("reviewer".to_owned(), "5h.left>=10".to_owned())),
            "{scope:?}"
        );
        let team_seats =
            resolve_call_seats(&effective, &machine, BlockName::Team, &team_call, scope).unwrap();
        assert_eq!(
            team_seats[0].headroom,
            Some(("forge.lead".to_owned(), "5h.left>=10".to_owned())),
            "{scope:?}"
        );
        for (block, call) in [
            (BlockName::Agent, &agent_call),
            (BlockName::Team, &team_call),
        ] {
            let accepted = resolve_resolved_seats(block, call, scope);
            let hold = check_accepted_headroom(
                &accepted,
                &effective,
                crate::config::effective::ProfileScope::Agents,
                &project,
                &runtime,
                now,
            )
            .unwrap_or_else(|err| {
                panic!("machine scope {scope:?} {block:?} must not fail: {err:#}")
            });
            assert!(
                hold.is_none(),
                "machine scope {scope:?} {block:?} must not hold: {hold:?}"
            );
        }
    }

    let repo_scopes = [
        StepScope::Doorway,
        repo_scope("repo_wf"),
        StepScope::PathUnder {
            name: "repo_wf".to_owned(),
            tier: WorkflowTier::Repo,
        },
    ];
    for scope in &repo_scopes {
        let agent_seats =
            resolve_call_seats(&effective, &machine, BlockName::Agent, &agent_call, scope).unwrap();
        assert_eq!(
            agent_seats[0].headroom,
            Some(("reviewer".to_owned(), "5h.left>=90".to_owned())),
            "{scope:?}"
        );
        let team_seats =
            resolve_call_seats(&effective, &machine, BlockName::Team, &team_call, scope).unwrap();
        assert_eq!(
            team_seats[0].headroom,
            Some(("forge.lead".to_owned(), "5h.left>=90".to_owned())),
            "{scope:?}"
        );
        for (block, call) in [
            (BlockName::Agent, &agent_call),
            (BlockName::Team, &team_call),
        ] {
            let accepted = resolve_resolved_seats(block, call, scope);
            let hold = check_accepted_headroom(
                &accepted,
                &effective,
                crate::config::effective::ProfileScope::Agents,
                &project,
                &runtime,
                now,
            )
            .expect("repo/doorway scope headroom check must succeed");
            assert!(
                hold.is_some(),
                "expected HeadroomHold for {scope:?} {block:?}, got None"
            );
        }
    }
}

#[test]
fn home_workflow_name_call_isolates_from_repo_while_repo_and_doorway_resolve_repo() {
    if crate::harness::schedule::test_homes::reexec_with_private_homes(
        "launcher::workflow_host::tests::home_workflow_name_call_isolates_from_repo_while_repo_and_doorway_resolve_repo",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (state, _runtime, _store, project) = test_room_store(tmp.path());
    let home = crate::disk::paths::rimz_home();

    write_fixture_file(
        &home,
        "agents/w2_reviewer.md",
        "---\ndescription: Home reviewer\nharness: claude\n---\nHome.\n",
    );
    write_fixture_file(
        &home,
        "teams/w2_forge.md",
        "---\ndescription: Home forge\nleader: lead\nstages: [HomeStage]\nroles:\n  - role: lead\n    profile: w2_reviewer\n    owns: [HomeStage]\n---\nHome forge.\n",
    );
    write_fixture_file(
        &home,
        "workflows/w2_helper/workflow.js",
        "export const meta = { name: 'w2_helper', description: 'home helper' }\n\
         export default async function () {\n\
           await agent({ profile: 'w2_reviewer', prompt: 'helper-agent' })\n\
           await team({ team: 'w2_forge', worktree: 'w2-wt', prompt: 'helper-team' })\n\
           return 'home-helper'\n\
         }\n",
    );
    write_fixture_file(
        &home,
        "workflows/w2_outer/sub.js",
        "export const meta = { name: 'sub', description: 'path wrapper' }\n\
         export default async function () { return await workflow({ name: 'w2_helper' }) }\n",
    );
    write_fixture_file(
        &home,
        "workflows/w2_outer/workflow.js",
        "export const meta = { name: 'w2_outer', description: 'home outer' }\n\
         export default async function () {\n\
           const direct = await workflow({ name: 'w2_helper' })\n\
           const viaPath = await workflow({ path: './sub.js' })\n\
           const viaScript = await workflow({ script: \"export const meta = { name: 'inline', description: 'inline' }\\nexport default async function () { return await workflow({ name: 'w2_helper' }) }\" })\n\
           return [direct, viaPath, viaScript]\n\
         }\n",
    );
    write_fixture_file(
        &home,
        "workflows/w2_outer_repo_only/workflow.js",
        "export const meta = { name: 'w2_outer_repo_only', description: 'home calling repo-only' }\n\
         export default async function () { return await workflow({ name: 'w2_repo_only' }) }\n",
    );

    write_fixture_file(
        &project,
        ".rimz/agents/w2_reviewer.md",
        "---\ndescription: Repo reviewer\nharness: codex\n---\nRepo.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/teams/w2_forge.md",
        "---\ndescription: Repo forge\nleader: lead\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: w2_reviewer\n    owns: [RepoStage]\n---\nRepo forge.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/w2_helper/agents/repo_emb.md",
        "---\ndescription: Repo embedded\nharness: codex\n---\nRepo emb.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/w2_helper/workflow.js",
        "export const meta = { name: 'w2_helper', description: 'repo helper' }\n\
         export default async function () { return 'repo-helper' }\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/w2_repo_only/workflow.js",
        "export const meta = { name: 'w2_repo_only', description: 'repo only' }\n\
         export default async function () { return 'repo-only' }\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/w2_repo_outer/sub.js",
        "export const meta = { name: 'repo_sub', description: 'repo path wrapper' }\n\
         export default async function () { return await workflow({ name: 'w2_helper' }) }\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/w2_repo_outer/workflow.js",
        "export const meta = { name: 'w2_repo_outer', description: 'repo outer' }\n\
         export default async function () {\n\
           const direct = await workflow({ name: 'w2_helper' })\n\
           const viaPath = await workflow({ path: './sub.js' })\n\
           const viaScript = await workflow({ script: \"export const meta = { name: 'inline', description: 'inline' }\\nexport default async function () { return await workflow({ name: 'w2_helper' }) }\" })\n\
           return [direct, viaPath, viaScript]\n\
         }\n",
    );
    let doorway_script = tmp.path().join("doorway.js");
    write_fixture_file(
        tmp.path(),
        "doorway.js",
        "export const meta = { name: 'doorway', description: 'doorway' }\n\
         export default async function () { return await workflow({ name: 'w2_helper' }) }\n",
    );

    let run_origin = |origin: crate::store::workflow_run::Origin| {
        let (status, steps) = run_inspected_origin(&state, &project, origin, false);
        (status.ended.expect("workflow run settles"), steps)
    };

    let (held_home, held_steps) = run_origin(crate::store::workflow_run::Origin::Name(
        "w2_outer".to_owned(),
    ));
    assert_eq!(
        held_home,
        Ending::Done {
            result: serde_json::json!(["home-helper", "home-helper", "home-helper"]),
        },
        "home workflow calling workflow({{ name }}) must resolve home copy while repo namesake is held"
    );
    assert_eq!(held_steps.len(), 6, "{held_steps:?}");
    for (label, kinds, _) in &held_steps {
        assert_eq!(
            kinds,
            &vec!["claude".to_owned()],
            "step `{label}` inside home w2_helper must resolve home claude"
        );
    }

    let (held_repo_only, _) = run_origin(crate::store::workflow_run::Origin::Name(
        "w2_outer_repo_only".to_owned(),
    ));
    match held_repo_only {
        Ending::Failed { reason, .. } => {
            assert!(
                reason.contains("no installed workflow is named `w2_repo_only`")
                    && !reason.contains("rimz trust grant"),
                "home caller targeting repo-only workflow must report missing, not held: {reason}"
            );
        }
        other => panic!("expected missing-workflow failure, got {other:?}"),
    }

    let (held_doorway, _) = run_origin(crate::store::workflow_run::Origin::Path(
        doorway_script.clone(),
    ));
    match held_doorway {
        Ending::Failed { reason, .. } => {
            assert!(
                reason.contains("rimz trust grant workflow:w2_helper"),
                "doorway path caller must still refuse held repo workflow: {reason}"
            );
        }
        other => panic!("expected held refusal on doorway path caller, got {other:?}"),
    }

    crate::trust::grant_with_roots(&project, &home).unwrap();

    let (granted_home, granted_steps) = run_origin(crate::store::workflow_run::Origin::Name(
        "w2_outer".to_owned(),
    ));
    assert_eq!(
        granted_home,
        Ending::Done {
            result: serde_json::json!(["home-helper", "home-helper", "home-helper"]),
        },
        "home workflow must still resolve home w2_helper after repo grant"
    );
    for (label, kinds, _) in &granted_steps {
        assert_eq!(kinds, &vec!["claude".to_owned()], "{label}");
    }

    let (granted_repo_only, _) = run_origin(crate::store::workflow_run::Origin::Name(
        "w2_outer_repo_only".to_owned(),
    ));
    match granted_repo_only {
        Ending::Failed { reason, .. } => {
            assert!(
                reason.contains("no installed workflow is named `w2_repo_only`"),
                "home caller must not see granted repo-only workflow: {reason}"
            );
        }
        other => panic!("expected missing-workflow failure, got {other:?}"),
    }

    let (granted_repo_outer, _) = run_origin(crate::store::workflow_run::Origin::Name(
        "w2_repo_outer".to_owned(),
    ));
    assert_eq!(
        granted_repo_outer,
        Ending::Done {
            result: serde_json::json!(["repo-helper", "repo-helper", "repo-helper"]),
        },
        "granted repo workflow must resolve repo w2_helper across direct, path, and script calls"
    );

    let (granted_doorway, _) = run_origin(crate::store::workflow_run::Origin::Path(doorway_script));
    assert_eq!(
        granted_doorway,
        Ending::Done {
            result: serde_json::json!("repo-helper"),
        },
        "doorway path caller must resolve granted repo w2_helper"
    );
}

#[test]
fn workflow_room_book_writes_booked_tier_for_machine_scopes_and_validates_by_tier() {
    if crate::harness::schedule::test_homes::reexec_with_private_homes(
        "launcher::workflow_host::tests::workflow_room_book_writes_booked_tier_for_machine_scopes_and_validates_by_tier",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let state = StatePaths::for_project_root(&project).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let _store = Store::open(state.clone(), runtime).unwrap();
    let ws_record = crate::workspace::record::WorkspaceRecord {
        layout: crate::disk::paths::WORKSPACE_LAYOUT,
        workspace_id: state.workspace_id.clone(),
        project_root: project.clone(),
        worktree_root: Some(project.clone()),
        session_name: "test-session".to_owned(),
        root_class: crate::workspace::RootClass::Repo,
        rimz_bin: None,
        rimz_build: None,
        host_pid_ns: None,
        pins: Default::default(),
        remote_control_off: Default::default(),
        agent_shell: None,
        terminal_path: None,
        skipped: Vec::new(),
        updated_at: Timestamp::now(),
    };
    crate::workspace::record::write(&state, &ws_record).unwrap();
    let home = crate::disk::paths::rimz_home();

    write_fixture_file(
        &home,
        "agents/worker.md",
        "---\ndescription: Home worker\nharness: claude\n---\nHome worker.\n",
    );
    write_fixture_file(
        &home,
        "teams/forge.md",
        "---\ndescription: Home forge\nleader: lead\nstages: [HomeStage]\nroles:\n  - role: lead\n    profile: worker\n    owns: [HomeStage]\n---\nHome forge.\n",
    );
    write_fixture_file(
        &home,
        "workflows/child/workflow.js",
        "export const meta = { name: 'child', description: 'home child', args: '{ homeOnly: string }' }\n\
         export default async function () { return 'home' }\n",
    );

    write_fixture_file(
        &project,
        ".rimz/agents/worker.md",
        "---\ndescription: Repo worker\nharness: codex\n---\nRepo worker.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/teams/forge.md",
        "---\ndescription: Repo forge\nleader: lead\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: worker\n    owns: [RepoStage]\n---\nRepo forge.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/child/workflow.js",
        "export const meta = { name: 'child', description: 'repo child', args: '{ repoOnly: string }' }\n\
         export default async function () { return 'repo' }\n",
    );
    write_fixture_file(
        &project,
        ".rimz/agents/repo_only_agent.md",
        "---\ndescription: Repo only agent\nharness: codex\n---\nRepo only.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/teams/repo_only_team.md",
        "---\ndescription: Repo only team\nleader: lead\nstages: [Build]\nroles:\n  - role: lead\n    profile: repo_only_agent\n    owns: [Build]\n---\nRepo only team.\n",
    );
    write_fixture_file(
        &project,
        ".rimz/workflows/repo_only_wf/workflow.js",
        "export const meta = { name: 'repo_only_wf', description: 'repo only wf' }\n\
         export default async function () { return 'repo-only' }\n",
    );

    let run_id = WorkflowRunId::new();
    let run_paths = state.workflow_run(&run_id);
    std::fs::create_dir_all(&run_paths.home).unwrap();
    let record = Record::sample(run_id.clone(), &project);
    std::fs::write(&run_paths.record, serde_json::to_vec(&record).unwrap()).unwrap();
    let room = WorkflowRoom::new(&state, &run_id);

    let path_under_machine = StepScope::PathUnder {
        name: "owner".to_owned(),
        tier: WorkflowTier::Machine,
    };
    let wf_machine = machine_scope("owner");
    let wf_repo = repo_scope("repo_owner");

    for (scope, prefix) in [(&wf_machine, "m-wf"), (&path_under_machine, "m-path")] {
        let standing = serde_json::json!({
            "name": format!("{prefix}-agent"),
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "agent",
            "arguments": { "profile": "worker", "prompt": "go" },
        });
        let res = room.book(&run_id, &standing, &project, scope);
        assert!(
            res.is_ok(),
            "held repo agent must not refuse machine booking ({prefix}): {res:?}"
        );

        let ephemeral_team = serde_json::json!({
            "name": format!("{prefix}-team"),
            "trigger": "at",
            "value": "5m",
            "worktree": "wt-team",
            "tool": "team",
            "arguments": { "team": "forge", "prompt": "go" },
        });
        let res = room.book(&run_id, &ephemeral_team, &project, scope);
        assert!(
            res.is_ok(),
            "held repo team must not refuse machine booking ({prefix}): {res:?}"
        );

        let wf_ok = serde_json::json!({
            "name": format!("{prefix}-wf"),
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "workflow",
            "arguments": { "name": "child", "args": { "homeOnly": "yes" } },
        });
        let res = room.book(&run_id, &wf_ok, &project, scope);
        assert!(
            res.is_ok(),
            "held repo workflow must not refuse machine booking ({prefix}): {res:?}"
        );

        let wf_bad_args = serde_json::json!({
            "name": format!("{prefix}-wf-bad"),
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "workflow",
            "arguments": { "name": "child", "args": { "repoOnly": "wrong" } },
        });
        let err = room
            .book(&run_id, &wf_bad_args, &project, scope)
            .unwrap_err();
        assert!(
            err.contains("homeOnly"),
            "machine booking must validate meta.args against home workflow: {err}"
        );
    }

    let loop_toml = std::fs::read_to_string(home.join("loop.toml")).unwrap();
    assert!(
        loop_toml.contains("booked-tier = \"machine\""),
        "{loop_toml}"
    );
    let instances_raw =
        std::fs::read_to_string(state.root.join("records/loop-instances.json")).unwrap();
    assert!(
        instances_raw.contains("\"booked-tier\"") && instances_raw.contains("\"machine\""),
        "{instances_raw}"
    );
    let initial_catalog =
        crate::harness::schedule::catalog::TaskCatalog::load(Some(&project)).unwrap();
    for key in ["m-wf-team", "m-path-team"] {
        assert_eq!(
            initial_catalog.visible()[key].entry().booked_tier,
            Some(WorkflowTier::Machine),
            "{key}"
        );
    }

    for scope in [&wf_repo, &StepScope::Doorway] {
        for (obj, expected) in [
            (
                serde_json::json!({
                    "name": "held-agent",
                    "trigger": "cron",
                    "value": "0 * * * *",
                    "tool": "agent",
                    "arguments": { "profile": "worker", "prompt": "go" },
                }),
                "repository item agent:worker is held (new); run `rimz trust grant agent:worker`",
            ),
            (
                serde_json::json!({
                    "name": "held-team",
                    "trigger": "cron",
                    "value": "0 * * * *",
                    "worktree": "wt-team",
                    "tool": "team",
                    "arguments": { "team": "forge", "prompt": "go" },
                }),
                "repository item team:forge is held (new); run `rimz trust grant team:forge`",
            ),
            (
                serde_json::json!({
                    "name": "held-wf",
                    "trigger": "cron",
                    "value": "0 * * * *",
                    "tool": "workflow",
                    "arguments": { "name": "child", "args": { "repoOnly": "yes" } },
                }),
                "repository item workflow:child is held (new); run `rimz trust grant workflow:child`",
            ),
        ] {
            let err = room.book(&run_id, &obj, &project, scope).unwrap_err();
            assert_eq!(
                err, expected,
                "repo/doorway booking must refuse held repo namesake ({scope:?}): {err}"
            );
        }
    }

    crate::trust::grant_with_roots(&project, &home).unwrap();

    for (tool, worktree, arguments) in [
        (
            "agent",
            None,
            serde_json::json!({ "profile": "repo_only_agent", "prompt": "go" }),
        ),
        (
            "team",
            Some("wt-team"),
            serde_json::json!({ "team": "repo_only_team", "prompt": "go" }),
        ),
        (
            "workflow",
            None,
            serde_json::json!({ "name": "repo_only_wf" }),
        ),
    ] {
        let mut obj = serde_json::json!({
            "name": format!("m-repo-only-{tool}"),
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": tool,
            "arguments": arguments,
        });
        if let Some(worktree) = worktree {
            obj["worktree"] = serde_json::json!(worktree);
        }
        assert!(
            room.book(&run_id, &obj, &project, &wf_machine).is_err(),
            "machine booking must fail on granted repo-only {tool}"
        );
    }

    for (scope, name) in [
        (&wf_repo, "repo-wf-ok"),
        (&StepScope::Doorway, "doorway-wf-ok"),
    ] {
        let obj = serde_json::json!({
            "name": name,
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "workflow",
            "arguments": { "name": "child", "args": { "repoOnly": "yes" } },
        });
        room.book(&run_id, &obj, &project, scope).unwrap();
    }
    let catalog = crate::harness::schedule::catalog::TaskCatalog::load(Some(&project)).unwrap();
    for name in ["repo-wf-ok", "doorway-wf-ok"] {
        assert_eq!(catalog.visible()[name].entry().booked_tier, None, "{name}");
    }
    for name in ["m-wf-agent", "m-wf-wf", "m-path-agent", "m-path-wf"] {
        assert_eq!(
            catalog.visible()[name].entry().booked_tier,
            Some(WorkflowTier::Machine),
            "{name}"
        );
    }
}

#[test]
fn workflow_room_book_omits_booked_tier_on_shell_rows() {
    if crate::harness::schedule::test_homes::reexec_with_private_homes(
        "launcher::workflow_host::tests::workflow_room_book_omits_booked_tier_on_shell_rows",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let state = StatePaths::for_project_root(&project).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let _store = Store::open(state.clone(), runtime).unwrap();
    let ws_record = crate::workspace::record::WorkspaceRecord {
        layout: crate::disk::paths::WORKSPACE_LAYOUT,
        workspace_id: state.workspace_id.clone(),
        project_root: project.clone(),
        worktree_root: Some(project.clone()),
        session_name: "test-session".to_owned(),
        root_class: crate::workspace::RootClass::Repo,
        rimz_bin: None,
        rimz_build: None,
        host_pid_ns: None,
        pins: Default::default(),
        remote_control_off: Default::default(),
        agent_shell: None,
        terminal_path: None,
        skipped: Vec::new(),
        updated_at: Timestamp::now(),
    };
    crate::workspace::record::write(&state, &ws_record).unwrap();
    let home = crate::disk::paths::rimz_home();

    let run_id = WorkflowRunId::new();
    let run_paths = state.workflow_run(&run_id);
    std::fs::create_dir_all(&run_paths.home).unwrap();
    let record = Record::sample(run_id.clone(), &project);
    std::fs::write(&run_paths.record, serde_json::to_vec(&record).unwrap()).unwrap();
    let room = WorkflowRoom::new(&state, &run_id);

    let wf_machine = machine_scope("owner");
    let path_under_machine = StepScope::PathUnder {
        name: "owner".to_owned(),
        tier: WorkflowTier::Machine,
    };

    for (scope, prefix) in [(&wf_machine, "m-wf"), (&path_under_machine, "m-path")] {
        let standing_shell = serde_json::json!({
            "name": format!("{prefix}-shell-standing"),
            "trigger": "cron",
            "value": "0 * * * *",
            "tool": "shell",
            "arguments": { "command": "true" },
        });
        room.book(&run_id, &standing_shell, &project, scope)
            .unwrap();

        let ephemeral_shell = serde_json::json!({
            "name": format!("{prefix}-shell-once"),
            "trigger": "at",
            "value": "5m",
            "tool": "shell",
            "arguments": { "command": "true" },
        });
        room.book(&run_id, &ephemeral_shell, &project, scope)
            .unwrap();
    }

    let loop_toml = std::fs::read_to_string(home.join("loop.toml")).unwrap();
    assert!(!loop_toml.contains("booked-tier"), "{loop_toml}");
    let instances_raw =
        std::fs::read_to_string(state.root.join("records/loop-instances.json")).unwrap();
    assert!(!instances_raw.contains("booked-tier"), "{instances_raw}");

    let catalog = crate::harness::schedule::catalog::TaskCatalog::load(Some(&project)).unwrap();
    for name in [
        "m-wf-shell-standing",
        "m-wf-shell-once",
        "m-path-shell-standing",
        "m-path-shell-once",
    ] {
        assert_eq!(catalog.visible()[name].entry().booked_tier, None, "{name}");
    }

    let task = catalog.visible()["m-wf-shell-standing"].clone();
    let mut fire = crate::harness::schedule::runner::TaskFire::new(
        "m-wf-shell-standing",
        task,
        &catalog,
        crate::harness::schedule::run_log::LoopRunMode::Manual,
        Timestamp::now(),
        std::sync::Arc::new(crate::config::MachineConfig::default()),
        None,
        std::time::Instant::now(),
    )
    .unwrap();
    let mut captured_starter = None;
    let plan = fire
        .prepare(
            &mut |_| Ok(()),
            &mut |cmd| {
                captured_starter = Some(cmd.starter.clone());
                Ok(WorkflowRunId::new())
            },
            &mut |_, _, _| {},
        )
        .unwrap();
    assert!(
        matches!(
            plan,
            crate::harness::schedule::runner::TaskFirePlan::Done(_)
        ),
        "{plan:?}"
    );
    assert!(
        matches!(
            captured_starter,
            Some(crate::store::workflow_run::Starter::Task {
                booked_tier: None,
                ..
            })
        ),
        "{captured_starter:?}"
    );
}

#[test]
fn workflow_report_skips_rested_conversation_on_starter_launch() {
    use crate::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let tmp = tempfile::tempdir().unwrap();
    let (state, runtime, store, project) = test_room_store(tmp.path());

    let kind = crate::ids::AgentKind::new_unchecked("claude");
    for id in ["a-rested", "b-active"] {
        store
            .append_event(&EventEnvelope::agent_launched(
                state.workspace_id.clone(),
                "test-session",
                &kind,
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: id.into(),
                    launch_id: Some("starter-launch".into()),
                    agent_name: id.to_owned(),
                    agent_name_explicit: false,
                    launch: crate::agents::LaunchParams::default(),
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: None,
                    runtime_owner: None,
                    worktree_path: Some(project.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
        let observation = crate::agents::AgentLifecycleObservation::new(
            Some(id.into()),
            crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
        );
        store
            .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
                session_name: "test-session",
                agent_kind: kind.clone(),
                event_name: "test",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
    }
    let rest_at = Timestamp::now() + jiff::SignedDuration::from_secs(60);
    let mut ctx = crate::agents::context::AgentContext::new(kind.as_str(), rest_at);
    ctx.settle = Some(crate::agents::context::TurnSettle::new(
        rest_at,
        crate::agents::context::TurnSettleOutcome::Complete,
    ));
    crate::store::agent_context::write(&runtime, kind.as_str(), "a-rested", &ctx, None, false)
        .unwrap();

    let mut record = Record::sample(WorkflowRunId::new(), &project);
    record.starter = Starter::Agent {
        kind,
        launch: "starter-launch".into(),
        detach: false,
    };
    record.ended = Some(crate::store::workflow_run::Ended {
        ending: Ending::Done {
            result: serde_json::Value::Null,
        },
        at: Timestamp::now(),
        open: Vec::new(),
    });
    report(&state, &record).unwrap();

    let messages = store.list_messages().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].agent_id.as_str(), "b-active");
}
