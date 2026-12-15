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

fn join(
    fake: &mut Fake,
    claims: bool,
    timeout: Duration,
    interrupt: Option<Interrupt>,
) -> serde_json::Value {
    let joined = join_shell("shell:otter", fake, timeout, claims, claims, &mut || {
        interrupt.clone()
    })
    .unwrap();
    serde_json::to_value(joined).unwrap()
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

    let joined = join_agent(
        &room,
        &snapshot,
        caller,
        "agent:target",
        (target, Some(target), target_name.clone()),
        Duration::ZERO,
        (&mut || None, &|| false),
    )
    .expect("join_agent returns status");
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
    let ended_join = join_agent(
        &room,
        &snapshot,
        caller,
        "agent:target",
        (target, Some(target), target_name),
        Duration::ZERO,
        (&mut || None, &|| false),
    )
    .expect("join_agent returns ended status");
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

    let minimal = serde_json::to_value(Joined::new("shell:otter", "running")).unwrap();
    let min_map = minimal.as_object().expect("minimal Joined is an object");
    assert!(
        !min_map.values().any(serde_json::Value::is_null),
        "minimal Joined emitted null: {minimal}"
    );
    let min_keys: BTreeSet<&str> = min_map.keys().map(String::as_str).collect();
    let required: BTreeSet<&str> = schema["required"]
        .as_array()
        .expect("schema required array")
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
    let props = schema["properties"]
        .as_object()
        .expect("schema properties object");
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
