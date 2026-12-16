use std::collections::VecDeque;

use super::*;
use crate::harness::schedule::run_log::{CheckRecord, LoopRunMode, LoopRunRecord, LoopRunResult};
use crate::harness::signal::WatchVerdict;

/// A shell whose row reads `rows` and whose history reads `ends`, poll by poll. A claim
/// answers `claimed`, and dropping it answers `dropped` (`false`: a fire took the row).
struct Fake {
    claimed: bool,
    dropped: bool,
    rows: VecDeque<bool>,
    ends: VecDeque<Option<LoopRunRecord>>,
    claims: Vec<bool>,
    present: bool,
    /// History reads made while the row still read present.
    early_reads: usize,
}

impl Fake {
    fn new(claimed: bool, rows: Vec<bool>, ends: Vec<Option<LoopRunRecord>>) -> Self {
        Self {
            claimed,
            dropped: true,
            rows: rows.into(),
            ends: ends.into(),
            claims: Vec::new(),
            present: true,
            early_reads: 0,
        }
    }
}

impl ShellSeam for Fake {
    fn claim(&mut self, until: Option<jiff::Timestamp>) -> anyhow::Result<bool> {
        self.claims.push(until.is_some());
        let held = if until.is_some() {
            self.claimed
        } else {
            self.dropped
        };
        self.present = held;
        Ok(held)
    }

    fn present(&mut self) -> anyhow::Result<bool> {
        self.present = self.rows.pop_front().unwrap_or(false);
        Ok(self.present)
    }

    fn ended(&mut self) -> anyhow::Result<Option<LoopRunRecord>> {
        if self.present {
            self.early_reads += 1;
        }
        Ok(self.ends.pop_front().flatten())
    }
}

fn ended(result: LoopRunResult, output: &std::path::Path) -> LoopRunRecord {
    let mut record = LoopRunRecord::new("shell-otter", result, LoopRunMode::Scheduled, 0);
    record.watch = Some(WatchVerdict::Exited {
        code: Some(3),
        elapsed_ms: 2_000,
    });
    record.check = Some(CheckRecord {
        code: Some(3),
        timed_out: false,
        output: String::new(),
        output_path: Some(output.to_owned()),
        duration_ms: None,
        agent: None,
    });
    record
}

impl ShellSeam for &mut Fake {
    fn claim(&mut self, until: Option<jiff::Timestamp>) -> anyhow::Result<bool> {
        (**self).claim(until)
    }

    fn present(&mut self) -> anyhow::Result<bool> {
        (**self).present()
    }

    fn ended(&mut self) -> anyhow::Result<Option<LoopRunRecord>> {
        (**self).ended()
    }
}

struct SharedFake(std::rc::Rc<RefCell<Fake>>);

impl ShellSeam for SharedFake {
    fn claim(&mut self, until: Option<jiff::Timestamp>) -> anyhow::Result<bool> {
        self.0.borrow_mut().claim(until)
    }

    fn present(&mut self) -> anyhow::Result<bool> {
        self.0.borrow_mut().present()
    }

    fn ended(&mut self) -> anyhow::Result<Option<LoopRunRecord>> {
        self.0.borrow_mut().ended()
    }
}

fn run_steps<S: ShellSeam>(
    steps: Vec<(&str, Step<'_, S>)>,
    timeout: Duration,
    settle: Duration,
    cancelled: &dyn Fn() -> bool,
    queued: impl FnMut() -> Option<Announcement>,
) -> Result<Vec<Joined>, Failure> {
    let run = execute_steps(steps, timeout, settle, cancelled, queued);
    finish_steps(run, cancelled, || {}, |_, _| {})
}

fn join(
    fake: &mut Fake,
    claims: bool,
    timeout: Duration,
    interrupt: Option<Interrupt>,
) -> serde_json::Value {
    let cancelled = matches!(interrupt, Some(Interrupt::Cancelled));
    let queued = match interrupt {
        Some(Interrupt::Queued(announcement)) => Some(announcement),
        _ => None,
    };
    let steps = vec![(
        "shell:otter",
        Step::Shell(ClaimedShell::new(fake, claims, claims)),
    )];
    let mut joined = run_steps(steps, timeout, CLAIM_SETTLE, &|| cancelled, || {
        queued.clone()
    })
    .unwrap();
    serde_json::to_value(joined.remove(0)).unwrap()
}

fn output_file() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("shell-otter.output");
    std::fs::write(&output, "failed here\n").unwrap();
    (dir, output)
}

fn done(output: &std::path::Path, hint: Option<&str>) -> serde_json::Value {
    let mut expected = serde_json::json!({
        "id": "shell:otter",
        "status": "done",
        "result": output.display().to_string(),
        "detail": "exit 3 after 2s · <1k tokens, 1 line",
    });
    if let Some(hint) = hint {
        expected["hint"] = serde_json::json!(hint);
    }
    expected
}

#[test]
fn a_shell_join_answers_the_outcome_its_claim_took_or_a_fire_sent_first() {
    let (_dir, output) = output_file();
    let mut answers = Vec::new();
    for (case, claimed, claims, rows, result, hint) in [
        (
            "claimed",
            true,
            true,
            vec![true, true, true],
            LoopRunResult::Joined,
            None,
        ),
        // The fire ran before the claim landed: its message carried the outcome to the caller.
        (
            "sent first",
            false,
            true,
            Vec::new(),
            LoopRunResult::Delivered,
            Some(ALSO_SENT),
        ),
        // Another owner's join claims nothing, and the message went to the shell's agent.
        (
            "not its agent",
            true,
            false,
            vec![true, true],
            LoopRunResult::Delivered,
            None,
        ),
    ] {
        let mut fake = Fake::new(
            claimed,
            rows,
            vec![None, None, Some(ended(result, &output))],
        );
        let answer = join(&mut fake, claims, Duration::from_secs(5), None);
        answers.push((
            case,
            answer == done(&output, hint),
            fake.claims.clone(),
            fake.early_reads,
        ));
    }
    assert_eq!(
        answers,
        [
            ("claimed", true, vec![true], 0),
            ("sent first", true, vec![true], 0),
            ("not its agent", true, Vec::new(), 0),
        ]
    );
}

#[test]
fn a_shell_join_waits_out_a_row_a_fire_took_and_never_answers_running_for_it() {
    let (_dir, output) = output_file();
    let joined = || Some(ended(LoopRunResult::Joined, &output));
    // History lands well after the row is gone, short of the deadline.
    let mut late = Fake::new(true, vec![false], [vec![None; 8], vec![joined()]].concat());
    // A queued message interrupts the join after a fire took its claim.
    let mut taken = Fake::new(true, vec![true], vec![None, None, joined()]);
    taken.dropped = false;
    let queued = Announcement {
        count: 1,
        senders: vec![crate::store::message::MessageSender::Human],
    };
    let answers = [
        join(&mut late, true, Duration::from_secs(5), None),
        join(
            &mut taken,
            true,
            Duration::from_secs(5),
            Some(Interrupt::Queued(queued)),
        ),
    ];
    assert_eq!(answers, [done(&output, None), done(&output, None)]);
    assert_eq!(taken.claims, [true, false]);
}

#[test]
fn a_shell_join_answers_a_cancel_under_its_claim_at_once() {
    let mut canceled = LoopRunRecord::new(
        "shell-otter",
        LoopRunResult::Canceled,
        LoopRunMode::Manual,
        0,
    );
    canceled.wakes = Some(crate::config::TaskTarget {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        session: "launch-session".into(),
        handle: "@otter".into(),
    });
    let mut fake = Fake::new(true, vec![false], vec![None, None, Some(canceled)]);
    let started = std::time::Instant::now();
    assert_eq!(
        join(&mut fake, true, Duration::from_secs(5), None),
        serde_json::json!({"id": "shell:otter", "status": "ended", "hint": CANCELED})
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "a canceled shell ends its join before the deadline: {:?}",
        started.elapsed()
    );
}

#[test]
fn a_shell_join_ends_on_a_row_gone_without_history_and_drops_its_claim_at_the_deadline() {
    let mut gone = Fake::new(true, Vec::new(), Vec::new());
    let started = std::time::Instant::now();
    assert_eq!(
        join(&mut gone, true, Duration::from_millis(400), None),
        serde_json::json!({"id": "shell:otter", "status": "ended", "hint": GONE})
    );
    assert!(
        started.elapsed() >= Duration::from_millis(400),
        "a row gone under the claim is waited out to the deadline: {:?}",
        started.elapsed()
    );
    let mut running = Fake::new(true, vec![true; 100], Vec::new());
    assert_eq!(
        join(&mut running, true, Duration::from_millis(400), None),
        serde_json::json!({"id": "shell:otter", "status": "running", "hint": WILL_REPORT})
    );
    assert_eq!(running.claims, [true, false]);
    assert_eq!(
        running.early_reads, 0,
        "history is read only once the row is gone"
    );
    let mut other = Fake::new(true, vec![true; 100], Vec::new());
    assert_eq!(
        join(&mut other, false, Duration::from_millis(400), None),
        serde_json::json!({"id": "shell:otter", "status": "running", "hint": NO_REPORT})
    );
}

#[test]
fn deadline_hint_predicates_cover_every_kind_and_edge_case() {
    use crate::agents::{AgentStatus, LaunchedBy, PermissionMode};
    use crate::config::CheckOn;
    use crate::ids::{AgentKind, AgentSessionId, FireId, TaskId, WorkspaceId};
    use crate::store::run::{ReportTo, RunRecord, TeamRun};
    use crate::store::workflow_run::Starter;

    let claude = AgentKind::new_unchecked("claude");
    let mut caller = AgentState::stub("claude", "caller-session", AgentStatus::Running);
    caller.launch_id = Some(AgentSessionId::from("launch-caller"));
    let mut other = AgentState::stub("claude", "other-session", AgentStatus::Running);
    other.launch_id = Some(AgentSessionId::from("launch-other"));

    // Subagent / agent cases.
    let mut child = AgentState::stub("claude", "child-session", AgentStatus::Running);
    child.launch_id = Some(AgentSessionId::from("launch-child"));
    child.parent_agent_id = Some(AgentSessionId::from("launch-caller"));
    child.parent_agent_kind = Some(claude.clone());
    child.launch_depth = Some(1);

    let mut run = RunRecord::new(
        WorkspaceId::from_project_root(Path::new("/repo")),
        claude.clone(),
        PermissionMode::Auto,
        "work".into(),
        Path::new("/repo").to_path_buf(),
    );
    run.report_to = ReportTo::Launcher;
    assert!(agent_reports_to_caller(Some(&run), &child, &caller));
    assert!(!agent_reports_to_caller(None, &child, &caller));
    assert!(!agent_reports_to_caller(Some(&run), &child, &other));

    let mut detached = run.clone();
    detached.report_to = ReportTo::Nobody;
    assert!(!agent_reports_to_caller(Some(&detached), &child, &caller));

    // Booked agent with `loop_on`: only `None`/`Any` guarantees a message on every outcome.
    let mut booked = AgentState::stub("claude", "booked-session", AgentStatus::Running);
    booked.launch_id = Some(AgentSessionId::from("launch-booked"));
    booked.loop_fire = Some(FireId::new(&TaskId::new()));
    booked.loop_booked_by = vec![LaunchedBy {
        kind: claude.clone(),
        agent_id: AgentSessionId::from("launch-caller"),
    }];
    booked.loop_on = None;
    assert!(agent_reports_to_caller(Some(&run), &booked, &caller));
    booked.loop_on = Some(CheckOn::Any);
    assert!(agent_reports_to_caller(Some(&run), &booked, &caller));
    booked.loop_on = Some(CheckOn::Fail);
    assert!(!agent_reports_to_caller(Some(&run), &booked, &caller));
    booked.loop_on = Some(CheckOn::Success);
    assert!(!agent_reports_to_caller(Some(&run), &booked, &caller));

    // Team cases.
    let mut leader = AgentState::stub("claude", "lead-session", AgentStatus::Running);
    leader.launch_id = Some(AgentSessionId::from("launch-lead"));
    leader.launched_by = Some(LaunchedBy {
        kind: claude.clone(),
        agent_id: AgentSessionId::from("launch-caller"),
    });
    let mut team_run = run.clone();
    team_run.team = Some(TeamRun {
        launch_id: AgentSessionId::from("launch-lead"),
        instance: "forge#root".parse().unwrap(),
    });
    assert!(team_reports_to_caller(Some(&team_run), &[&leader], &caller));
    assert!(!team_reports_to_caller(None, &[&leader], &caller));
    assert!(!team_reports_to_caller(Some(&team_run), &[&leader], &other));
    assert!(!team_reports_to_caller(Some(&team_run), &[], &caller));
    let mut detached_team = team_run.clone();
    detached_team.report_to = ReportTo::Nobody;
    assert!(!team_reports_to_caller(
        Some(&detached_team),
        &[&leader],
        &caller
    ));

    // Workflow cases.
    let wf_record = |starter: Starter, report: bool| {
        let mut record = crate::store::workflow_run::Record::sample(
            crate::ids::WorkflowRunId::new(),
            Path::new("/repo"),
        );
        record.starter = starter;
        record.report = report;
        record
    };
    assert!(!workflow_reports_to_caller(
        &wf_record(Starter::Hand, false),
        &caller
    ));
    assert!(workflow_reports_to_caller(
        &wf_record(
            Starter::Agent {
                kind: claude.clone(),
                launch: AgentSessionId::from("launch-caller"),
                detach: false,
            },
            true,
        ),
        &caller
    ));
    // An agent-started resumed run sets `report` back to true, so a message is still owed;
    // once `report` is false, no message will come.
    assert!(!workflow_reports_to_caller(
        &wf_record(
            Starter::Agent {
                kind: claude.clone(),
                launch: AgentSessionId::from("launch-caller"),
                detach: false,
            },
            false,
        ),
        &caller
    ));
    assert!(!workflow_reports_to_caller(
        &wf_record(
            Starter::Agent {
                kind: claude.clone(),
                launch: AgentSessionId::from("launch-caller"),
                detach: true,
            },
            false,
        ),
        &caller
    ));
    assert!(!workflow_reports_to_caller(
        &wf_record(
            Starter::Agent {
                kind: claude.clone(),
                launch: AgentSessionId::from("launch-other"),
                detach: false,
            },
            true,
        ),
        &caller
    ));
    let task_starter = |on: Option<CheckOn>, to: &str| Starter::Task {
        task: "nightly".into(),
        fire: FireId::new(&TaskId::new()),
        evidence: None,
        facts: serde_json::Value::Null,
        manual: false,
        booked_by: vec![LaunchedBy {
            kind: claude.clone(),
            agent_id: AgentSessionId::from(to),
        }],
        booked_tier: None,
        on,
    };
    assert!(workflow_reports_to_caller(
        &wf_record(task_starter(None, "launch-caller"), true),
        &caller
    ));
    assert!(workflow_reports_to_caller(
        &wf_record(task_starter(Some(CheckOn::Any), "launch-caller"), true),
        &caller
    ));
    // A resumed task-started run keeps `report: false`, so no message will reach the booker.
    assert!(!workflow_reports_to_caller(
        &wf_record(task_starter(None, "launch-caller"), false),
        &caller
    ));
    assert!(!workflow_reports_to_caller(
        &wf_record(task_starter(Some(CheckOn::Fail), "launch-caller"), true),
        &caller
    ));
    assert!(!workflow_reports_to_caller(
        &wf_record(task_starter(Some(CheckOn::Success), "launch-caller"), true),
        &caller
    ));
    assert!(!workflow_reports_to_caller(
        &wf_record(task_starter(None, "launch-other"), true),
        &caller
    ));

    // Shell cases.
    assert!(shell_reports_to_caller(true, Some(None)));
    assert!(shell_reports_to_caller(true, Some(Some(CheckOn::Any))));
    assert!(!shell_reports_to_caller(true, Some(Some(CheckOn::Fail))));
    assert!(!shell_reports_to_caller(true, Some(Some(CheckOn::Success))));
    assert!(!shell_reports_to_caller(true, None));
    assert!(!shell_reports_to_caller(false, Some(None)));

    // Queued prompt overrides deadline hint, naming senders and turn-end delivery; cancel has none.
    let queued = Announcement {
        count: 1,
        senders: vec![crate::store::message::MessageSender::Human],
    };
    assert_eq!(
        Joined::stopped("subagent:x", Some(Interrupt::Queued(queued)), true)
            .hint
            .as_deref(),
        Some("1 message from user arrives when you end your turn")
    );
    assert_eq!(
        Joined::stopped("subagent:x", Some(Interrupt::Cancelled), true).hint,
        None
    );
    assert_eq!(
        Joined::stopped("subagent:x", None, true).hint.as_deref(),
        Some(WILL_REPORT)
    );
    assert_eq!(
        Joined::stopped("subagent:x", None, false).hint.as_deref(),
        Some(NO_REPORT)
    );
}

#[test]
fn join_timeout_schema_matches_bounds() {
    assert_eq!(TIMEOUT_DEFAULT.as_secs() % 60, 0);
    assert_eq!(TIMEOUT_MAX.as_secs() % 60, 0);
    let expected = format!(
        "default `{}m`, max `{}m`",
        TIMEOUT_DEFAULT.as_secs() / 60,
        TIMEOUT_MAX.as_secs() / 60,
    );
    let schema = serde_json::to_value(schemars::schema_for!(crate::mcp::catalog::JoinArgs))
        .expect("JoinArgs schema serializes");
    let description = schema["properties"]["timeout"]["description"]
        .as_str()
        .unwrap();
    assert!(
        description.contains(&expected),
        "unexpected join timeout schema description (expected `{expected}`): {description}"
    );
}

#[test]
fn join_agent_keeps_waiting_when_a_same_kind_peer_joins_the_lane() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = crate::WorkspaceId::from_project_root(dir.path());
    let store = crate::Store::open(
        crate::StatePaths::under(workspace_id.clone(), dir.path()).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), dir.path()).unwrap(),
    )
    .unwrap();
    let workspace = crate::ResolvedWorkspace {
        workspace_id,
        project_root: dir.path().into(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: dir.path().into(),
        worktree_branch: None,
        session_name: "room".into(),
        mux_hint: None,
    };
    let mut probe = crate::testkit::agent_state(
        "claude",
        "probe",
        jiff::Timestamp::from_second(1_000).unwrap(),
    );
    probe.worktree_path = Some(dir.path().to_string_lossy().into_owned());
    crate::testkit::set_lane(&mut probe, "pair");
    let lane = probe.lane.expect("testkit::set_lane sets lane");
    let launch_req = |kind: &str, id: &str| crate::store::writer::AgentLaunchRequest {
        kind: crate::ids::AgentKind::new_unchecked(kind),
        login: crate::store::writer::LaunchLogin::RoomDefault,
        agent_id: crate::ids::AgentSessionId::from(id),
        name: crate::store::writer::AgentLaunchName::Mint,
        launch: crate::agents::LaunchParams {
            lane: Some(lane.clone()),
            ..Default::default()
        },
        run_id: None,
        prompt: None,
    };
    let scope = || crate::store::writer::AgentLaunchScope {
        session_name: "room".to_owned(),
        cwd: dir.path().to_path_buf(),
        branch: None,
        description: None,
    };
    let _initial = store
        .begin_agent_launch_batch(
            &[
                launch_req("codex", "launch_caller"),
                launch_req("claude", "launch_target"),
            ],
            scope(),
        )
        .unwrap();
    let room = Room { workspace, store };
    let snapshot = room.alive_snapshot().unwrap();
    let caller = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "launch_caller")
        .expect("caller in snapshot");
    let target = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "launch_target")
        .expect("target in snapshot");
    let target_name = target.name.clone().expect("minted target name");

    // A second claude joins the same lane after `snapshot` was read (before the first poll).
    room.store
        .append_event(&crate::EventEnvelope::agent_launched(
            room.workspace.workspace_id.clone(),
            &room.workspace.session_name,
            &crate::ids::AgentKind::new_unchecked("claude"),
            crate::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: crate::ids::AgentSessionId::from("sess-peer-claude"),
                launch_id: Some(crate::ids::AgentSessionId::from("sess-peer-claude")),
                agent_name: "calm-owl".to_owned(),
                agent_name_explicit: false,
                launch: crate::agents::LaunchParams {
                    lane: Some(lane),
                    ..Default::default()
                },
                state: crate::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(crate::ids::PaneId::from_parts(
                    crate::ids::MuxName::Zellij,
                    "terminal_peer",
                )),
                runtime_owner: None,
                worktree_path: Some(dir.path().to_string_lossy().into_owned()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        ))
        .unwrap();
    let after = room.store.snapshot_cached().unwrap();
    assert!(
        after
            .agents
            .iter()
            .any(|agent| agent.agent_id == target.agent_id)
            && after
                .agents
                .iter()
                .any(|agent| agent.agent_id.as_str() == "sess-peer-claude"),
        "both the joined claude and the newly arrived peer must be live"
    );

    let AgentJoinPlan::Wait {
        target: selected_target,
        reader,
        will_report,
    } = select_agent_target(
        &room,
        &snapshot,
        caller,
        "agent:target",
        (target, Some(target), target_name.clone()),
    )
    .expect("select_agent_target picks pinned agent")
    else {
        panic!("expected live agent wait plan");
    };
    let (joined, _) = wait_agent_target(
        &room.store,
        &reader,
        "agent:target",
        selected_target,
        will_report,
        Duration::ZERO,
        &mut || None,
    )
    .expect("wait_agent_target returns status");
    assert_eq!(
        joined.status, "running",
        "join must stay pending on the pinned instance when a same-kind peer joins (hint: {:?})",
        joined.hint
    );

    // Once the joined instance ends while the second claude stays live, the join must end
    // instead of following the other claude.
    let ended = crate::agents::AgentLifecycleObservation::new(
        Some(target.agent_id.clone()),
        crate::agents::LifecycleSignal::Ended,
    );
    room.store
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            room.workspace.workspace_id.clone(),
            &room.workspace.session_name,
            target.kind.as_str(),
            "test-ended",
            &ended,
        ))
        .unwrap();
    let AgentJoinPlan::Wait {
        target: ended_target,
        reader,
        will_report,
    } = select_agent_target(
        &room,
        &snapshot,
        caller,
        "agent:target",
        (target, Some(target), target_name),
    )
    .expect("select_agent_target picks pinned agent")
    else {
        panic!("expected live agent wait plan");
    };
    let (ended_join, _) = wait_agent_target(
        &room.store,
        &reader,
        "agent:target",
        ended_target,
        will_report,
        Duration::ZERO,
        &mut || None,
    )
    .expect("wait_agent_target returns ended status");
    assert_eq!(
        ended_join.status, "ended",
        "join must not follow another claude after the pinned instance exits"
    );
}

#[test]
fn join_output_schema_matches_serialized_payloads() {
    use std::collections::BTreeSet;

    let schema = crate::mcp::catalog::TOOLS
        .iter()
        .find(|tool| tool.name == "join")
        .expect("join tool in catalog")
        .output_schema()
        .expect("join output schema");
    assert_eq!(schema["type"], serde_json::json!("object"));
    assert_eq!(schema["required"], serde_json::json!(["joined"]));
    let joined_prop = &schema["properties"]["joined"];
    assert_eq!(joined_prop["type"], serde_json::json!("array"));
    let item_schema = &joined_prop["items"];
    assert_eq!(item_schema["type"], serde_json::json!("object"));

    let minimal = serde_json::to_value(Joined::new("shell:otter", "running")).unwrap();
    let min_map = minimal.as_object().expect("minimal Joined is an object");
    assert!(
        !min_map.values().any(serde_json::Value::is_null),
        "minimal Joined emitted null: {minimal}"
    );
    let min_keys: BTreeSet<&str> = min_map.keys().map(String::as_str).collect();
    let required: BTreeSet<&str> = item_schema["required"]
        .as_array()
        .expect("item schema required array")
        .iter()
        .map(|v| v.as_str().expect("required name is string"))
        .collect();
    assert_eq!(min_keys, required);

    let populated = serde_json::to_value(Joined {
        id: "team:fix".to_owned(),
        status: "done",
        result: Some("shipped".to_owned()),
        detail: Some("exit 0".to_owned()),
        report: Some("board"),
        hint: Some("done".to_owned()),
    })
    .unwrap();
    let pop_map = populated
        .as_object()
        .expect("populated Joined is an object");
    let props = item_schema["properties"]
        .as_object()
        .expect("item schema properties object");
    let pop_keys: BTreeSet<&str> = pop_map.keys().map(String::as_str).collect();
    let prop_keys: BTreeSet<&str> = props.keys().map(String::as_str).collect();
    assert_eq!(pop_keys, prop_keys);
    for (key, value) in pop_map {
        assert!(
            value.is_string(),
            "field {key} serialized as {value}, expected string"
        );
        assert_eq!(
            props[key]["type"].as_str(),
            Some("string"),
            "schema property {key} did not declare type string: {}",
            props[key]
        );
    }
}

#[test]
fn shell_listed_after_another_id_is_claimed_before_earlier_wait_and_released_on_error() {
    use std::rc::Rc;

    let (_dir, output) = output_file();
    let fake = Rc::new(RefCell::new(Fake::new(
        true,
        vec![false],
        vec![Some(ended(LoopRunResult::Joined, &output))],
    )));
    let observed = Rc::clone(&fake);
    let steps = vec![
        (
            "subagent:first",
            Step::Wait(Box::new(move |_deadline, _interrupt| {
                assert_eq!(
                    observed.borrow().claims,
                    [true],
                    "later shell must be claimed before earlier id starts waiting"
                );
                Ok(Joined::done("subagent:first", Some("ok".to_owned()), None))
            })),
        ),
        (
            "shell:otter",
            Step::Shell(ClaimedShell::new(SharedFake(Rc::clone(&fake)), true, true)),
        ),
    ];
    let joined = run_steps(
        steps,
        Duration::from_secs(5),
        CLAIM_SETTLE,
        &|| false,
        || None,
    )
    .expect("steps complete");
    let values: Vec<_> = joined
        .into_iter()
        .map(|entry| serde_json::to_value(entry).unwrap())
        .collect();
    assert_eq!(
        values,
        [
            serde_json::json!({"id": "subagent:first", "status": "done", "result": "ok"}),
            done(&output, None),
        ]
    );
    assert_eq!(fake.borrow().claims, [true]);

    let failing_shell = Rc::new(RefCell::new(Fake::new(true, vec![true; 10], Vec::new())));
    let observed = Rc::clone(&failing_shell);
    let steps = vec![
        (
            "subagent:first",
            Step::Wait(Box::new(move |_deadline, _interrupt| {
                assert_eq!(observed.borrow().claims, [true]);
                Err(Failure::new("earlier step failed"))
            })),
        ),
        (
            "shell:otter",
            Step::Shell(ClaimedShell::new(
                SharedFake(Rc::clone(&failing_shell)),
                true,
                true,
            )),
        ),
    ];
    let err = run_steps(
        steps,
        Duration::from_secs(5),
        CLAIM_SETTLE,
        &|| false,
        || None,
    )
    .err()
    .expect("earlier failure aborts call");
    assert_eq!(err.error, "earlier step failed");
    assert_eq!(
        failing_shell.borrow().claims,
        [true, false],
        "shell claim must be released when an earlier step fails"
    );
}

#[test]
fn multiple_shells_share_one_settle_window_past_the_deadline() {
    let (_dir, output) = output_file();
    let timeout = Duration::from_millis(200);
    let settle = Duration::from_millis(250);
    let mut a = Fake::new(true, vec![true; 100], Vec::new());
    let mut b = Fake::new(true, vec![true; 100], Vec::new());
    let mut c = Fake::new(true, vec![true; 100], Vec::new());
    a.dropped = false;
    b.dropped = false;
    c.dropped = false;
    let started = Instant::now();
    let joined = run_steps(
        vec![
            (
                "shell:a",
                Step::Shell(ClaimedShell::new(&mut a, true, true)),
            ),
            (
                "shell:b",
                Step::Shell(ClaimedShell::new(&mut b, true, true)),
            ),
            (
                "shell:c",
                Step::Shell(ClaimedShell::new(&mut c, true, true)),
            ),
        ],
        timeout,
        settle,
        &|| false,
        || None,
    )
    .expect("all three shells resolve");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= timeout + settle,
        "shared settle window ended too early: {elapsed:?}"
    );
    assert!(
        elapsed < timeout + settle * 3,
        "settle window restarted per shell: {elapsed:?}"
    );
    let statuses: Vec<_> = joined
        .iter()
        .map(|entry| (entry.id.as_str(), entry.status, entry.hint.as_deref()))
        .collect();
    assert_eq!(
        statuses,
        [
            ("shell:a", "ended", Some(GONE)),
            ("shell:b", "ended", Some(GONE)),
            ("shell:c", "ended", Some(GONE)),
        ]
    );
    assert_eq!(
        (a.claims, b.claims, c.claims),
        (vec![true, false], vec![true, false], vec![true, false])
    );

    let mut first = Fake::new(
        true,
        vec![true; 100],
        vec![None, Some(ended(LoopRunResult::Joined, &output))],
    );
    let mut second = Fake::new(
        true,
        vec![true; 100],
        vec![None, Some(ended(LoopRunResult::Joined, &output))],
    );
    first.dropped = false;
    second.dropped = false;
    let joined = run_steps(
        vec![
            (
                "shell:first",
                Step::Shell(ClaimedShell::new(&mut first, true, true)),
            ),
            (
                "shell:second",
                Step::Shell(ClaimedShell::new(&mut second, true, true)),
            ),
        ],
        Duration::from_millis(150),
        Duration::from_millis(600),
        &|| false,
        || None,
    )
    .expect("both shells settle within shared window");
    assert_eq!(
        joined
            .iter()
            .map(|entry| (entry.id.as_str(), entry.status))
            .collect::<Vec<_>>(),
        [("shell:first", "done"), ("shell:second", "done")]
    );
}

#[test]
fn latched_interrupt_holds_the_same_reason_for_later_running_ids_while_finished_ids_answer_done() {
    let queued = Announcement {
        count: 1,
        senders: vec![crate::store::message::MessageSender::Human],
    };
    let mut once = Some(queued);
    let mut shell = Fake::new(true, vec![true; 100], Vec::new());
    let steps = vec![
        (
            "subagent:a",
            Step::Wait(Box::new(|_deadline, interrupt| {
                let why = interrupt();
                Ok(Joined::stopped("subagent:a", why, true))
            })),
        ),
        (
            "subagent:b",
            Step::Wait(Box::new(|_deadline, _interrupt| {
                Ok(Joined::done(
                    "subagent:b",
                    Some("finished".to_owned()),
                    None,
                ))
            })),
        ),
        (
            "shell:c",
            Step::Shell(ClaimedShell::new(&mut shell, true, true)),
        ),
    ];
    let joined = run_steps(
        steps,
        Duration::from_secs(5),
        CLAIM_SETTLE,
        &|| false,
        || once.take(),
    )
    .expect("latched interrupt returns partial result");
    let values: Vec<_> = joined
        .into_iter()
        .map(|entry| serde_json::to_value(entry).unwrap())
        .collect();
    let expected_hint = "1 message from user arrives when you end your turn";
    assert_eq!(
        values,
        [
            serde_json::json!({"id": "subagent:a", "status": "running", "hint": expected_hint}),
            serde_json::json!({"id": "subagent:b", "status": "done", "result": "finished"}),
            serde_json::json!({"id": "shell:c", "status": "running", "hint": expected_hint}),
        ]
    );
    assert_eq!(shell.claims, [true, false]);
}

#[test]
fn dedupe_and_combine_id_failures_preserve_order_distinct_hints_and_ask_rule() {
    let raw: Vec<String> = ["a", "b", "a", "c", "b"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(dedupe_ids(&raw), ["a", "b", "c"]);

    let single = combine_id_failures(1, vec![("ask:12345678", refuse_ask())]);
    assert!(matches!(single, JoinErr::Ask(ref f) if f.error == "cannot join an ask"));

    let two_asks = combine_id_failures(
        2,
        vec![
            ("ask:11111111", refuse_ask()),
            ("ask:22222222", refuse_ask()),
        ],
    );
    match two_asks {
        JoinErr::Ask(failure) => {
            assert_eq!(
                failure.error,
                "ask:11111111: cannot join an ask; ask:22222222: cannot join an ask"
            );
            assert_eq!(
                failure
                    .hint
                    .as_deref()
                    .unwrap()
                    .matches("end your turn")
                    .count(),
                1
            );
        }
        JoinErr::Other(failure) => panic!("expected Ask, got Other: {failure:?}"),
    }

    let one_bad_ask_among_two = combine_id_failures(2, vec![("ask:11111111", refuse_ask())]);
    assert!(matches!(
        one_bad_ask_among_two,
        JoinErr::Ask(ref f) if f.error == "ask:11111111: cannot join an ask"
    ));

    let mixed = combine_id_failures(
        3,
        vec![
            ("shell:other", owned::refused("shell:other").into()),
            (
                "subagent:nobody",
                Failure::new("no subagent named `nobody`")
                    .with_hint("`tasks` lists what you started, by id")
                    .into(),
            ),
            ("ask:11111111", refuse_ask()),
        ],
    );
    match mixed {
        JoinErr::Other(failure) => {
            assert_eq!(
                failure.error,
                "shell:other was started by another agent; subagent:nobody: no subagent named \
                 `nobody`; ask:11111111: cannot join an ask"
            );
            let hint = failure.hint.as_deref().unwrap();
            assert!(hint.contains("stop and join act on what you started"));
            assert!(hint.contains("`tasks` lists what you started, by id"));
            assert!(hint.contains("end your turn"));
        }
        JoinErr::Ask(failure) => panic!("expected Other, got Ask: {failure:?}"),
    }
}

#[test]
fn claimed_shell_checks_row_before_interrupt_and_preserves_queued_announcement() {
    let (_dir, output) = output_file();
    let queued = Announcement {
        count: 1,
        senders: vec![crate::store::message::MessageSender::Human],
    };
    let mut queued_reads = 0usize;
    let mut shell = Fake::new(
        true,
        vec![false],
        vec![Some(ended(LoopRunResult::Joined, &output))],
    );
    let joined = run_steps(
        vec![(
            "shell:otter",
            Step::Shell(ClaimedShell::new(&mut shell, true, true)),
        )],
        Duration::from_secs(5),
        CLAIM_SETTLE,
        &|| false,
        || {
            queued_reads += 1;
            Some(queued.clone())
        },
    )
    .expect("claimed shell finishes from history");
    assert_eq!(
        serde_json::to_value(&joined[0]).unwrap(),
        done(&output, None)
    );
    assert_eq!(
        queued_reads, 0,
        "a shell that exited before wait entry must not read or consume a queued announcement"
    );
    assert_eq!(shell.claims, [true]);
}

#[test]
fn wait_steps_receive_the_same_shared_deadline() {
    let first_deadline = RefCell::new(None);
    let second_deadline = RefCell::new(None);
    let first_ref = &first_deadline;
    let second_ref = &second_deadline;
    let steps: Vec<(&str, Step<'_, &mut Fake>)> = vec![
        (
            "subagent:a",
            Step::Wait(Box::new(move |deadline, _interrupt| {
                *first_ref.borrow_mut() = Some(deadline);
                std::thread::sleep(Duration::from_millis(50));
                Ok(Joined::done("subagent:a", Some("a".to_owned()), None))
            })),
        ),
        (
            "subagent:b",
            Step::Wait(Box::new(move |deadline, _interrupt| {
                *second_ref.borrow_mut() = Some(deadline);
                Ok(Joined::done("subagent:b", Some("b".to_owned()), None))
            })),
        ),
    ];
    let joined = run_steps(
        steps,
        Duration::from_secs(5),
        CLAIM_SETTLE,
        &|| false,
        || None,
    )
    .expect("both waits complete");
    assert_eq!(joined.len(), 2);
    let d1 = first_deadline
        .into_inner()
        .expect("first wait received deadline");
    let d2 = second_deadline
        .into_inner()
        .expect("second wait received deadline");
    assert_eq!(d1, d2, "both wait steps must share one deadline");
}

#[test]
fn finish_steps_delivers_consumed_shells_only_when_call_ends_without_answering() {
    let (_dir, output) = output_file();

    let mut answered = Fake::new(
        true,
        vec![false],
        vec![Some(ended(LoopRunResult::Joined, &output))],
    );
    let mut marked = false;
    let mut delivered = Vec::new();
    let run = execute_steps(
        vec![(
            "shell:answered",
            Step::Shell(ClaimedShell::new(&mut answered, true, true)),
        )],
        Duration::from_secs(5),
        CLAIM_SETTLE,
        &|| false,
        || None,
    );
    let joined = finish_steps(
        run,
        &|| false,
        || marked = true,
        |id, record| delivered.push((id.to_owned(), claimed_shell_message(id, record))),
    )
    .expect("answered call succeeds");
    assert_eq!(joined.len(), 1);
    assert!(marked, "answered call marks settled runs");
    assert!(
        delivered.is_empty(),
        "answered call must deliver no consumed shell: {delivered:?}"
    );

    let mut cancel_shell = Fake::new(
        true,
        vec![false],
        vec![Some(ended(LoopRunResult::Joined, &output))],
    );
    let mut ready_from_history = Fake::new(
        false,
        Vec::new(),
        vec![Some(ended(LoopRunResult::Delivered, &output))],
    );
    let mut marked = false;
    let mut delivered = Vec::new();
    let run = execute_steps(
        vec![
            (
                "shell:history",
                Step::Ready(shell_outcome(
                    "shell:history",
                    &ended(LoopRunResult::Joined, &output),
                    true,
                )),
            ),
            (
                "shell:sent-first",
                Step::Shell(ClaimedShell::new(&mut ready_from_history, true, true)),
            ),
            (
                "subagent:slow",
                Step::Wait(Box::new(|_deadline, interrupt| {
                    Ok(Joined::stopped("subagent:slow", interrupt(), true))
                })),
            ),
            (
                "shell:consumed",
                Step::Shell(ClaimedShell::new(&mut cancel_shell, true, true)),
            ),
        ],
        Duration::from_secs(5),
        CLAIM_SETTLE,
        &|| true,
        || None,
    );
    let _ = finish_steps(
        run,
        &|| true,
        || marked = true,
        |id, record| delivered.push((id.to_owned(), claimed_shell_message(id, record))),
    );
    assert!(!marked, "cancelled call must skip mark_joined");
    assert_eq!(delivered.len(), 1, "only claimed Joined shell delivered");
    assert_eq!(delivered[0].0, "shell:consumed");
    assert!(
        delivered[0].1.contains("shell:consumed")
            && delivered[0]
                .1
                .contains("exit 3 after 2s · <1k tokens, 1 line")
            && delivered[0].1.contains(&output.display().to_string())
            && delivered[0].1.contains("ended without answering"),
        "{}",
        delivered[0].1
    );

    let mut before_err = Fake::new(
        true,
        vec![false],
        vec![Some(ended(LoopRunResult::Joined, &output))],
    );
    let mut after_err_consumed = Fake::new(
        true,
        vec![false],
        vec![Some(ended(LoopRunResult::Joined, &output))],
    );
    after_err_consumed.dropped = false;
    let mut after_err_running = Fake::new(true, vec![true; 10], Vec::new());
    let mut marked = false;
    let mut delivered = Vec::new();
    let run = execute_steps(
        vec![
            (
                "shell:before",
                Step::Shell(ClaimedShell::new(&mut before_err, true, true)),
            ),
            (
                "subagent:broken",
                Step::Wait(Box::new(|_deadline, _interrupt| {
                    Err(Failure::new("later step failed"))
                })),
            ),
            (
                "shell:after-done",
                Step::Shell(ClaimedShell::new(&mut after_err_consumed, true, true)),
            ),
            (
                "shell:after-running",
                Step::Shell(ClaimedShell::new(&mut after_err_running, true, true)),
            ),
        ],
        Duration::from_secs(5),
        Duration::from_millis(200),
        &|| false,
        || None,
    );
    let err = finish_steps(
        run,
        &|| false,
        || marked = true,
        |id, _record| delivered.push(id.to_owned()),
    )
    .err()
    .expect("failed later step surfaces error");
    assert_eq!(err.error, "later step failed");
    assert!(!marked, "failed call must skip mark_joined");
    assert_eq!(
        delivered,
        ["shell:before", "shell:after-done"],
        "each consumed shell is delivered once in input order"
    );
    assert_eq!(after_err_running.claims, [true, false]);
}
