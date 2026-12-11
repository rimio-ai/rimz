use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize};

use jiff::Timestamp;

use super::*;
use crate::pane::{RuntimeOwner, RuntimeOwnerKind};

type SleepHook = Box<dyn FnMut(&FakeHost) + Send>;

/// A machine the test scripts: a queue in a tempdir, a clock that only
/// `sleep` moves, and readings the sleep hook may change as time passes.
struct FakeHost {
    dir: tempfile::TempDir,
    clock: AtomicU64,
    owner: Mutex<Owner>,
    dead: Mutex<Vec<u32>>,
    foreign: Mutex<Vec<u32>>,
    allows_maintenance: AtomicBool,
    pressure: Mutex<Result<Pressure, String>>,
    memory: Mutex<Result<u64, String>>,
    disk: Mutex<u64>,
    disk_reads: Mutex<Vec<PathBuf>>,
    rooms: Mutex<BTreeMap<String, Result<Vec<AgentState>, String>>>,
    agent_reads: AtomicUsize,
    on_sleep: Mutex<Option<SleepHook>>,
    on_check: Mutex<Option<SleepHook>>,
    check_answer: Mutex<Result<(Option<i32>, bool), String>>,
    check_stdout: Mutex<Option<String>>,
    check_stderr_line: Mutex<String>,
    checks: Mutex<Vec<StartGroup>>,
    check_commands: Mutex<Vec<Option<String>>>,
    check_timeouts: Mutex<Vec<Duration>>,
}

impl FakeHost {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            dir: tempfile::tempdir().expect("tempdir"),
            clock: AtomicU64::new(1_000_000),
            owner: Mutex::new(Owner {
                pid: 1,
                start: None,
            }),
            dead: Mutex::new(Vec::new()),
            foreign: Mutex::new(Vec::new()),
            allows_maintenance: AtomicBool::new(true),
            pressure: Mutex::new(Ok(Pressure {
                avg10: 0.0,
                avg60: 0.0,
            })),
            memory: Mutex::new(Ok(u64::MAX)),
            disk: Mutex::new(u64::MAX),
            disk_reads: Mutex::new(Vec::new()),
            rooms: Mutex::new(BTreeMap::new()),
            agent_reads: AtomicUsize::new(0),
            on_sleep: Mutex::new(None),
            on_check: Mutex::new(None),
            check_answer: Mutex::new(Ok((Some(0), false))),
            check_stdout: Mutex::new(None),
            check_stderr_line: Mutex::new(String::new()),
            checks: Mutex::new(Vec::new()),
            check_commands: Mutex::new(Vec::new()),
            check_timeouts: Mutex::new(Vec::new()),
        })
    }

    /// The seam as the gate takes it.
    fn host(self: &Arc<Self>) -> Arc<dyn Host> {
        Arc::clone(self) as Arc<dyn Host>
    }

    /// Run `hook` after every sleep, with the clock already advanced.
    fn on_sleep(&self, hook: impl FnMut(&FakeHost) + Send + 'static) {
        *self.on_sleep.lock().unwrap() = Some(Box::new(hook));
    }

    /// Milliseconds since the fake clock started.
    fn elapsed_ms(&self) -> u64 {
        self.clock.load(Ordering::SeqCst) - 1_000_000
    }

    fn set_pressure(&self, avg10: f32, avg60: f32) {
        *self.pressure.lock().unwrap() = Ok(Pressure { avg10, avg60 });
    }

    fn tickets(&self) -> usize {
        ticket_paths(&self.queue_dir()).unwrap().len()
    }

    fn checked_groups(&self) -> Vec<StartGroup> {
        self.checks.lock().unwrap().clone()
    }

    /// Every path free disk was read at, in order.
    fn disk_reads(&self) -> Vec<PathBuf> {
        self.disk_reads.lock().unwrap().clone()
    }

    /// Become another process, as a second `rimz loop run` would be.
    fn become_owner(&self, pid: u32) {
        self.owner.lock().unwrap().pid = pid;
    }

    /// Move the clock and run the sleep hook, as time passing between fires.
    fn sleep(&self, duration: Duration) {
        self.clock
            .fetch_add(duration_ms(duration), Ordering::SeqCst);
        let hook = self.on_sleep.lock().unwrap().take();
        if let Some(mut hook) = hook {
            hook(self);
            self.on_sleep.lock().unwrap().get_or_insert(hook);
        }
    }

    fn kill(&self, pid: u32) {
        self.dead.lock().unwrap().push(pid);
    }

    fn mark_foreign(&self, pid: u32) {
        self.foreign.lock().unwrap().push(pid);
    }

    fn set_allows_maintenance(&self, allowed: bool) {
        self.allows_maintenance.store(allowed, Ordering::SeqCst);
    }

    fn set_agents(&self, workspace: &WorkspaceId, agents: Vec<AgentState>) {
        self.rooms
            .lock()
            .unwrap()
            .insert(workspace.to_string(), Ok(agents));
    }
}

impl Host for FakeHost {
    fn check_cache(&self) -> PathBuf {
        self.dir.path().join("checks.json")
    }

    fn start_stamps(&self) -> PathBuf {
        self.dir.path().join("start-stamps.json")
    }

    fn check(
        &self,
        config: &ThrottleConfig,
        _run: &Run,
        group: &StartGroup,
        timeout: Duration,
    ) -> Result<crate::harness::check_run::CheckOutcome, String> {
        self.checks.lock().unwrap().push(group.clone());
        self.check_commands
            .lock()
            .unwrap()
            .push(config.check.clone());
        self.check_timeouts.lock().unwrap().push(timeout);
        if let Some(mut hook) = self.on_check.lock().unwrap().take() {
            hook(self);
        }
        let stdout = self.check_stdout.lock().unwrap().clone();
        let stderr_line = self.check_stderr_line.lock().unwrap().clone();
        self.check_answer
            .lock()
            .unwrap()
            .clone()
            .map(|(code, timed_out)| {
                crate::harness::check_run::CheckOutcome::new(
                    code == Some(0),
                    timed_out,
                    String::new(),
                    code,
                )
                .with_streams(stdout, stderr_line)
            })
    }

    fn now_ms(&self) -> u64 {
        self.clock.load(Ordering::SeqCst)
    }

    fn sleep(&self, duration: Duration) {
        FakeHost::sleep(self, duration);
    }
    fn queue_dir(&self) -> PathBuf {
        self.dir.path().join("queue")
    }

    fn queue_lock(&self) -> PathBuf {
        self.dir.path().join("queue.lock")
    }

    fn owner(&self) -> Owner {
        self.owner.lock().unwrap().clone()
    }

    fn owner_liveness(&self, owner: &Owner) -> crate::proc::ProcessLiveness {
        if self.dead.lock().unwrap().contains(&owner.pid) {
            crate::proc::ProcessLiveness::Dead
        } else if self.foreign.lock().unwrap().contains(&owner.pid) {
            crate::proc::ProcessLiveness::ForeignNamespace
        } else {
            crate::proc::ProcessLiveness::Live
        }
    }

    fn is_foreign_pid_ns(&self, _workspace: &WorkspaceId) -> bool {
        !self.allows_maintenance.load(Ordering::SeqCst)
    }

    fn pressure(&self, _resource: Resource) -> Result<Pressure, String> {
        self.pressure.lock().unwrap().clone()
    }

    fn memory_available(&self) -> Result<u64, String> {
        self.memory.lock().unwrap().clone()
    }

    fn disk_free(&self, at: &Path) -> Result<u64, String> {
        self.disk_reads.lock().unwrap().push(at.to_path_buf());
        Ok(*self.disk.lock().unwrap())
    }

    fn workspaces(&self) -> Result<Vec<WorkspaceId>, String> {
        let mut workspaces: Vec<_> = self
            .rooms
            .lock()
            .unwrap()
            .keys()
            .map(|id| WorkspaceId::parse(id).expect("workspace id"))
            .collect();
        workspaces.sort_by_key(ToString::to_string);
        Ok(workspaces)
    }

    fn agents(&self, workspace: &WorkspaceId) -> Result<Vec<AgentState>, String> {
        self.agent_reads.fetch_add(1, Ordering::SeqCst);
        self.rooms
            .lock()
            .unwrap()
            .get(&workspace.to_string())
            .cloned()
            .unwrap_or_else(|| Ok(Vec::new()))
    }
}

fn config(text: &str) -> ThrottleConfig {
    toml::from_str(text).expect("throttle config")
}

/// A ticket queued with a workflow or step limit still reads, as a turn outside the machine gate.
#[test]
fn ticket_scopes_preserve_legacy_machine_turns_and_read_limited_turns() {
    let legacy = serde_json::json!({
        "owner":{"pid":1,"start":null}, "task":"nightly", "root":"/repo",
        "checkout":"/repo", "enqueued_ms":1, "state":"admitted"
    });
    let mut limited = legacy.clone();
    limited["machine_gated"] = serde_json::json!(false);
    limited["limit"] = serde_json::json!({"workflow":"review", "step":"build"});
    let results: Vec<_> = [legacy, limited]
        .into_iter()
        .map(|value| {
            let ticket: Ticket = serde_json::from_value(value).unwrap();
            let value = serde_json::to_value(ticket).unwrap();
            (value["machine_gated"].clone(), value["limit"].clone())
        })
        .collect();
    assert_eq!(
        results,
        [
            (serde_json::json!(true), serde_json::Value::Null),
            (serde_json::json!(false), serde_json::Value::Null)
        ]
    );
}

fn workspace() -> WorkspaceId {
    WorkspaceId::from_project_root(Path::new("/repo"))
}

fn run(task: &str) -> Run {
    Run {
        task: task.to_owned(),
        fire: None,
        root: PathBuf::from("/repo"),
        checkout: PathBuf::from("/repo"),
        disk: PathBuf::from("/repo"),
        workspace: workspace(),
        groups: vec![StartGroup {
            kind: AgentKind::new_unchecked("claude"),
            account: None,
            agents: 1,
        }],
        gives_up_ms: None,
        skip: false,
        automation_stamped: true,
        fail_on_check_error: false,
    }
}

fn agent(id: &str, status: AgentStatus) -> AgentState {
    AgentState {
        status,
        name: Some(id.to_owned()),
        ..crate::testkit::agent_state("claude", id, Timestamp::now())
    }
}

/// The row a launch commit writes: its own launch reference, mid-turn.
fn launched(reference: &str) -> AgentState {
    AgentState {
        launch_id: Some(AgentSessionId::from(reference)),
        ..agent(reference, AgentStatus::Running)
    }
}

fn admitted(attempt: Attempt) -> (Turn, Option<Duration>) {
    match attempt {
        Attempt::Turn(turn) => (turn, None),
        other => panic!("expected a turn, got {other:?}"),
    }
}

pub(crate) fn assert_committed_launch_counts_once(launch: impl FnOnce(Turn) -> Vec<AgentState>) {
    let fake = FakeHost::new();
    let configured = config("max-parallel-agents=2");
    let candidate = run("first");
    let (turn, _) = admitted(admit_quiet(&fake, &configured, &candidate));
    let rows = launch(turn.clone());
    assert_eq!(rows.len(), 1, "the launch batch committed");
    assert!(open(&rows[0]), "the committed row still occupies a slot");
    fake.set_agents(&candidate.workspace, rows);
    let next = try_admit_in(&fake.host(), &configured, &candidate).unwrap();
    assert!(
        matches!(next, Attempt::Turn(_)),
        "one slot is still free: {next:?}"
    );
}

fn admit_quiet(fake: &Arc<FakeHost>, config: &ThrottleConfig, run: &Run) -> Attempt {
    let run = Run {
        gives_up_ms: run.gives_up_ms.or(Some(fake.now_ms() + 1_800_000)),
        ..run.clone()
    };
    try_admit_in(&fake.host(), config, &run).expect("admit")
}

/// One pass for a ticket that is not this thread's, as its owner would run it.
fn step(fake: &FakeHost, config: &ThrottleConfig, run: &Run, ticket: &Path) -> Option<String> {
    pass(fake, config, run, Some(ticket), fake.now_ms(), &mut None)
        .expect("pass")
        .hold()
        .map(|hold| hold.text)
}

fn enqueue_as(fake: &FakeHost, pid: u32, run: &Run) -> PathBuf {
    fake.become_owner(pid);
    fake.clock.fetch_add(1, Ordering::SeqCst);
    let path = paths::loop_throttle_ticket_in(&fake.queue_dir(), fake.now_ms());
    write_ticket(&path, &Ticket::new(fake, run, fake.now_ms())).expect("enqueue");
    path
}

#[test]
fn automation_counts_inherited_children_but_not_user_agents() {
    let fake = FakeHost::new();
    let mut parent = agent("parent", AgentStatus::Idle);
    parent.automation = Some(crate::agents::Automation::Loop);
    let mut child = parent.clone();
    child.agent_id = "child".into();
    child.name = Some("child".into());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.launch_depth = Some(1);
    fake.set_agents(
        &workspace(),
        vec![parent, child, agent("user", AgentStatus::Waiting)],
    );
    let hold = limit_hold(
        fake.as_ref(),
        &config("max-parallel-automation=2"),
        &run("next"),
        0,
    )
    .unwrap();
    assert_eq!(
        hold.map(|hold| hold.text),
        Some("2 of 2 automated agents open (@parent, @child)".into())
    );
    let hold = limit_hold(
        fake.as_ref(),
        &config("max-parallel-agents=3"),
        &run("next"),
        0,
    )
    .unwrap();
    assert_eq!(
        hold.map(|hold| hold.text),
        Some("3 of 3 agents open (@parent, @child, +1)".into())
    );
}

#[test]
fn oversized_groups_refuse_machine_admission() {
    for key in ["max-parallel-agents", "max-parallel-automation"] {
        let fake = FakeHost::new();
        let configured = config(&format!("{key}=2"));
        let mut candidate = run("oversized");
        candidate.groups[0].agents = 3;
        candidate.gives_up_ms = Some(fake.now_ms() + 1_000);
        let expected = format!(
            "this start opens 3 agents, more than {key} = 2 allows; raise it in ~/.rimz/config.toml"
        );
        let one_shot = try_admit_in(&fake.host(), &configured, &candidate);
        assert!(one_shot.is_err(), "{key}: {one_shot:?}");
        assert_eq!(one_shot.unwrap_err().to_string(), expected);
        assert_eq!(fake.elapsed_ms(), 0, "an impossible start never waits");
        assert_eq!(fake.tickets(), 0);
    }
}

#[test]
fn cap_holds_name_the_incoming_group_separately_from_open_agents() {
    for (key, label) in [
        ("max-parallel-agents", ""),
        ("max-parallel-automation", "automated "),
    ] {
        let fake = FakeHost::new();
        let mut opened = [agent("a", AgentStatus::Idle), agent("b", AgentStatus::Idle)];
        for agent in &mut opened {
            agent.automation = Some(crate::agents::Automation::Loop);
        }
        fake.set_agents(&workspace(), opened.into());
        let mut candidate = run("pair");
        candidate.groups[0].agents = 2;
        let hold = limit_hold(fake.as_ref(), &config(&format!("{key}=3")), &candidate, 0)
            .unwrap()
            .unwrap();
        assert_eq!(
            hold.text,
            format!("2 of 3 {label}agents open (@a, @b); this start opens 2")
        );
    }
}

#[test]
fn machine_stagger_is_stamped_by_a_report_and_releases_at_the_exact_gap() {
    let fake = FakeHost::new();
    let configured = config("stagger='30s'\nmax-parallel-agents=10");
    let Attempt::Turn(turn) = try_admit_in(&fake.host(), &configured, &run("first")).unwrap()
    else {
        panic!("a gated start takes a turn");
    };
    assert!(!fake.start_stamps().exists());
    let mut adopted = launched("first");
    adopted.agent_id = "provider-first".into();
    adopted.status = AgentStatus::Idle;
    fake.set_agents(&workspace(), vec![adopted]);
    turn.report_launch(&workspace(), &"first".into());
    let held = try_admit_in(&fake.host(), &configured, &run("next")).unwrap();
    assert!(matches!(held, Attempt::Held(hold) if hold.text == "next start in 30s"));
    fake.clock.fetch_add(29_999, Ordering::SeqCst);
    let held = try_admit_in(&fake.host(), &configured, &run("next")).unwrap();
    assert!(matches!(held, Attempt::Held(hold) if hold.text == "next start in 1s"));
    fake.clock.fetch_add(1, Ordering::SeqCst);
    assert!(matches!(
        try_admit_in(&fake.host(), &configured, &run("next")).unwrap(),
        Attempt::Turn(_)
    ));
}

#[test]
fn capacity_nonblocking_holds_leave_no_ticket_and_do_not_check_behind_limits() {
    let results: Vec<_> = ["queue", "limit", "full", "error"]
        .into_iter()
        .map(|case| {
            let fake = FakeHost::new();
            let mut configured = config("check = 'capacity'\n");
            let _holder = if case == "queue" {
                Some(admitted(admit_quiet(&fake, &config(""), &run("first"))).0)
            } else {
                None
            };
            match case {
                "limit" => {
                    configured.min_memory = Some("1GB".into());
                    *fake.memory.lock().unwrap() = Ok(0);
                }
                "full" => *fake.check_answer.lock().unwrap() = Ok((Some(75), false)),
                "error" => *fake.check_answer.lock().unwrap() = Ok((Some(2), false)),
                _ => {}
            }
            let before = fake.tickets();
            let attempt = try_admit_in(&fake.host(), &configured, &run("next")).unwrap();
            let kind = match attempt {
                Attempt::Held(hold) => Some(hold.kind),
                _ => None,
            };
            (
                kind,
                fake.tickets() == before,
                fake.checks.lock().unwrap().len(),
            )
        })
        .collect();
    assert_eq!(
        results,
        [
            (Some(HoldKind::Queue), true, 0),
            (Some(HoldKind::Memory), true, 0),
            (Some(HoldKind::Capacity), true, 1),
            (Some(HoldKind::CheckFailed), true, 1),
        ]
    );
}

#[test]
fn capacity_system_check_receives_the_room_pin_checkout_and_group_environment() {
    let dir = tempfile::tempdir().unwrap();
    let mut run = run("nightly");
    run.root = dir.path().to_owned();
    run.checkout = run.root.clone();
    run.groups[0].account = Some("work".parse().unwrap());
    run.groups[0].agents = 2;
    let configured = ThrottleConfig {
        check: Some(
            concat!(
                "test \"$PWD\" = \"$RIMZ_PROJECT_ROOT\" && ",
                "test -n \"$RIMZ_WORKSPACE_ID\" && ",
                "start_vars=$(env | grep '^RIMZ_START_' | sort) && ",
                "expected=$(printf 'RIMZ_START_ACCOUNT=work\\nRIMZ_START_AGENTS=2\\nRIMZ_START_KIND=claude\\nRIMZ_START_TASK=nightly') && ",
                "test \"$start_vars\" = \"$expected\" && ",
                "printf 'ignored stdout\\n' && ",
                "printf 'stderr note\\n' >&2"
            )
            .to_owned(),
        ),
        ..Default::default()
    };
    let checked = SystemHost
        .check(
            &configured,
            &run,
            &run.groups[0],
            configured.check_timeout(),
        )
        .expect("check must run");
    assert!(
        checked.passed(),
        "check must receive the exact launch environment; output={}",
        checked.output()
    );
    assert_eq!(checked.stdout(), None);
    assert_eq!(checked.stderr_line(), "stderr note");
}

#[test]
fn capacity_check_holds_an_admitted_turn_without_holding_the_queue_lock() {
    let fake = FakeHost::new();
    let weak = Arc::downgrade(&fake);
    *fake.on_check.lock().unwrap() = Some(Box::new(move |fake| {
        let lock = WorkspaceLock::try_acquire(&fake.queue_lock()).unwrap();
        assert!(
            lock.is_some(),
            "the script must not run under the queue lock"
        );
        drop(lock);
        let paths = ticket_paths(&fake.queue_dir()).unwrap();
        assert_eq!(paths.len(), 1);
        assert_eq!(
            read_ticket(&paths[0]).unwrap().unwrap().state,
            TicketState::Admitted
        );
        let second =
            try_admit_in(&weak.upgrade().unwrap().host(), &config(""), &run("second")).unwrap();
        assert!(
            matches!(&second, Attempt::Held(hold) if hold.text == "queued: 1 start ahead"),
            "{second:?}"
        );
        assert_eq!(fake.tickets(), 1);
    }));
    let attempt = try_admit_in(&fake.host(), &config("check = 'capacity'"), &run("first")).unwrap();
    assert!(matches!(attempt, Attempt::Turn(_)), "{attempt:?}");
    assert_eq!(fake.checks.lock().unwrap().len(), 1);
    drop(attempt);
    assert_eq!(fake.tickets(), 0);
}

#[test]
fn a_skipped_start_admitted_behind_a_checking_turn_holds_that_turns_recheck() {
    let fake = FakeHost::new();
    let weak = Arc::downgrade(&fake);
    let skipped = Arc::new(Mutex::new(None));
    let kept = Arc::clone(&skipped);
    *fake.on_check.lock().unwrap() = Some(Box::new(move |_| {
        let mut second = run("second");
        second.skip = true;
        // The fake holds its check hook while it runs, so this start writes its ticket unchecked.
        let host = weak.upgrade().unwrap().host();
        let attempt = try_admit_in(&host, &config(""), &second).unwrap();
        assert!(
            matches!(&attempt, Attempt::Turn(_)),
            "the skipped start passed the checking turn ahead of it: {attempt:?}"
        );
        *kept.lock().unwrap() = Some(attempt);
    }));
    let attempt = try_admit_in(&fake.host(), &config("check = 'capacity'"), &run("first")).unwrap();
    assert!(
        matches!(&attempt, Attempt::Held(hold)
            if hold.kind == HoldKind::Queue && hold.text == "queued: 1 start ahead"),
        "{attempt:?}"
    );
    assert_eq!(fake.tickets(), 1, "only the skipped start keeps a ticket");
    drop(skipped);
}

#[test]
fn capacity_checks_refresh_open_counts_after_running_off_lock() {
    let configured = config("check='capacity'\nmax-parallel-agents=1");
    {
        let fake = FakeHost::new();
        *fake.on_check.lock().unwrap() = Some(Box::new(|fake| {
            fake.set_agents(&workspace(), vec![agent("new", AgentStatus::Idle)]);
        }));
        let mut candidate = run("nightly");
        candidate.gives_up_ms = Some(fake.now_ms() + 1_000);
        let expected = "1 of 1 agents open (@claude (@new))";
        let attempt = try_admit_in(&fake.host(), &configured, &candidate).unwrap();
        assert!(
            matches!(&attempt, Attempt::Held(hold) if hold.text == expected),
            "{attempt:?}"
        );
        assert_eq!(fake.tickets(), 0);
    }
}

#[test]
fn capacity_answers_and_cache_distinguish_full_errors_and_success() {
    let answers = [
        Ok((Some(0), false)),
        Ok((Some(75), false)),
        Ok((Some(2), false)),
        Ok((None, true)),
        Ok((None, false)),
        Err("cannot spawn".to_owned()),
    ];
    let reasons = [
        None,
        Some("claude: no capacity (your check)"),
        Some("capacity check failing: claude exit 2"),
        Some("capacity check failing: claude timed out after 30s"),
        Some("capacity check failing: claude terminated by signal"),
        Some("capacity check failing: claude cannot spawn"),
    ];
    let results: Vec<_> = answers
        .into_iter()
        .zip(reasons)
        .map(|(answer, reason)| {
            let fake = FakeHost::new();
            *fake.check_answer.lock().unwrap() = answer;
            let configured = config("check = 'capacity'");
            let mut kinds = Vec::new();
            for _ in 0..2 {
                let attempt = try_admit_in(&fake.host(), &configured, &run("first")).unwrap();
                kinds.push(match attempt {
                    Attempt::Turn(_) => None,
                    Attempt::Held(hold) => {
                        assert_eq!(Some(hold.text.as_str()), reason);
                        Some(hold.kind)
                    }
                });
            }
            let checks = fake.checks.lock().unwrap().len();
            fake.clock.fetch_add(60_000, Ordering::SeqCst);
            drop(try_admit_in(&fake.host(), &configured, &run("first")).unwrap());
            let after_expiry = fake.checks.lock().unwrap().len();
            (kinds, checks, after_expiry)
        })
        .collect();
    assert_eq!(
        results,
        [
            (vec![None, None], 2, 3),
            (vec![Some(HoldKind::Capacity); 2], 1, 2),
            (vec![Some(HoldKind::CheckFailed); 2], 1, 2),
            (vec![Some(HoldKind::CheckFailed); 2], 1, 2),
            (vec![Some(HoldKind::CheckFailed); 2], 1, 2),
            (vec![Some(HoldKind::CheckFailed); 2], 1, 2),
        ]
    );
}

#[test]
fn capacity_holds_are_cached_per_kind_and_account_and_diagnose_the_latest_error() {
    let fake = FakeHost::new();
    let configured = config("check = 'capacity'");
    *fake.check_answer.lock().unwrap() = Ok((Some(2), false));
    drop(try_admit_in(&fake.host(), &configured, &run("first")).unwrap());
    let errors = check_errors_in(fake.as_ref(), &configured);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("claude") && errors[0].contains("exit 2"),
        "{errors:?}"
    );
    let mut other = run("other");
    other.groups[0].account = Some("work".parse().unwrap());
    *fake.check_answer.lock().unwrap() = Ok((Some(0), false));
    assert!(matches!(
        try_admit_in(&fake.host(), &configured, &other).unwrap(),
        Attempt::Turn(_)
    ));
    assert_eq!(
        check_errors_in(fake.as_ref(), &configured).len(),
        1,
        "another account cannot clear an error"
    );
    fake.clock.fetch_add(60_000, Ordering::SeqCst);
    drop(try_admit_in(&fake.host(), &configured, &run("first")).unwrap());
    assert!(check_errors_in(fake.as_ref(), &configured).is_empty());
}

#[test]
fn failing_checks_lead_mixed_capacity_reasons_and_the_doctor_cache() {
    let fake = FakeHost::new();
    let configured = config("check='capacity'");
    let mut candidate = run("first");
    *fake.check_answer.lock().unwrap() = Ok((Some(75), false));
    check_groups(fake.as_ref(), &configured, &candidate).unwrap();
    candidate.groups.push(StartGroup {
        kind: AgentKind::new_unchecked("codex"),
        account: Some("work".parse().unwrap()),
        agents: 1,
    });
    *fake.check_answer.lock().unwrap() = Ok((Some(2), false));
    let CheckGroups::Held(held) = check_groups(fake.as_ref(), &configured, &candidate).unwrap()
    else {
        panic!("expected held groups");
    };
    assert_eq!(held.kind, HoldKind::CheckFailed);
    assert_eq!(
        held.text,
        "capacity check failing: codex/work exit 2; claude: no capacity (your check)"
    );
    assert_eq!(
        check_errors_in(fake.as_ref(), &configured),
        ["capacity check failing: codex/work exit 2"]
    );
}

#[test]
fn capacity_check_stops_at_the_give_up_instant_without_caching_an_error() {
    let fake = FakeHost::new();
    let cut_at_the_bound = |fake: &FakeHost| {
        *fake.on_check.lock().unwrap() = Some(Box::new(|fake| {
            let timeout = *fake.check_timeouts.lock().unwrap().last().unwrap();
            fake.clock.fetch_add(duration_ms(timeout), Ordering::SeqCst);
            *fake.check_answer.lock().unwrap() = Ok((None, true));
        }));
    };
    cut_at_the_bound(&fake);
    let run = Run {
        gives_up_ms: Some(fake.now_ms() + 3_000),
        ..run("first")
    };
    let attempt = try_admit_in(&fake.host(), &config("check = 'capacity'"), &run).unwrap();
    assert!(matches!(attempt, Attempt::Held(_)), "{attempt:?}");
    assert!(read_verdicts(fake.as_ref()).is_empty());
    assert_eq!(fake.tickets(), 0);
}

#[test]
fn capacity_removed_check_stops_reporting_cached_errors() {
    let fake = FakeHost::new();
    *fake.check_answer.lock().unwrap() = Ok((Some(2), false));
    drop(try_admit_in(&fake.host(), &config("check = 'capacity'"), &run("first")).unwrap());
    assert!(check_errors_in(fake.as_ref(), &config("")).is_empty());
}

#[test]
fn capacity_check_timeout_keeps_its_first_stderr_line() {
    let dir = tempfile::tempdir().unwrap();
    let mut run = run("first");
    run.root = dir.path().to_owned();
    run.checkout = run.root.clone();
    let configured = config("check = 'echo boom >&2; sleep 5'\ncheck-timeout = '1s'");
    let timeout = configured.check_timeout();
    let checked = SystemHost.check(&configured, &run, &run.groups[0], timeout);
    let verdict = check_answer(checked, timeout);
    assert_eq!(
        (verdict.answer, verdict.detail),
        (CheckAnswer::Error, "timed out after 1s: boom".to_owned())
    );
}

#[test]
fn capacity_check_bounds_pipe_holders_after_the_leader_exits() {
    let dir = tempfile::tempdir().unwrap();
    let mut run = run("first");
    run.root = dir.path().to_owned();
    run.checkout = run.root.clone();
    let configured = config("check = 'sleep 3 & exit 75'\ncheck-timeout = '1s'");
    let started = std::time::Instant::now();
    let checked = SystemHost
        .check(
            &configured,
            &run,
            &run.groups[0],
            configured.check_timeout(),
        )
        .unwrap();
    assert_eq!(checked.code(), Some(75));
    assert!(!checked.timed_out());
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "pipe holders exceeded the timeout"
    );
}

#[test]
fn capacity_check_extends_the_ceiling_but_provider_reports_still_release_it() {
    let results: Vec<_> = [false, true]
        .into_iter()
        .map(|report| {
            let fake = FakeHost::new();
            let configured = config("check = 'capacity'");
            let (first, _) = admitted(admit_quiet(&fake, &configured, &run("first")));
            fake.set_agents(&workspace(), vec![launched("launch_a")]);
            first.report_launch(&workspace(), &AgentSessionId::from("launch_a"));
            fake.clock.fetch_add(1_000, Ordering::SeqCst);
            let held = try_admit_in(&fake.host(), &configured, &run("next")).unwrap();
            if report {
                let mut adopted = launched("provider-session");
                adopted.launch_id = Some(AgentSessionId::from("launch_a"));
                fake.set_agents(&workspace(), vec![adopted]);
            } else {
                fake.clock.fetch_add(119_000, Ordering::SeqCst);
            }
            let released = try_admit_in(&fake.host(), &configured, &run("next")).unwrap();
            (
                matches!(held, Attempt::Held(_)),
                matches!(released, Attempt::Turn(_)),
            )
        })
        .collect();
    assert_eq!(results, [(true, true); 2]);
}

#[test]
fn capacity_only_denied_kinds_hold_and_slow_checks_do_not_extend_cache_freshness() {
    let fake = FakeHost::new();
    let mut run = run("first");
    run.groups.push(StartGroup {
        kind: AgentKind::new_unchecked("codex"),
        account: None,
        agents: 1,
    });
    *fake.on_check.lock().unwrap() = Some(Box::new(|fake| {
        fake.clock.fetch_add(60_000, Ordering::SeqCst);
        *fake.check_answer.lock().unwrap() = Ok((Some(75), false));
    }));
    let configured = config("check = 'capacity'");
    let attempt = try_admit_in(&fake.host(), &configured, &run).unwrap();
    let Attempt::Held(hold) = attempt else {
        panic!("all denied groups must hold: {attempt:?}");
    };
    assert_eq!(
        hold.kinds,
        [
            AgentKind::new_unchecked("claude"),
            AgentKind::new_unchecked("codex")
        ]
    );
    *fake.check_answer.lock().unwrap() = Ok((Some(0), false));
    let attempt = try_admit_in(&fake.host(), &configured, &run).unwrap();
    let Attempt::Held(hold) = attempt else {
        panic!("the second group's cached hold must remain: {attempt:?}");
    };
    assert_eq!(hold.kinds, [AgentKind::new_unchecked("codex")]);
    assert_eq!(
        fake.checked_groups().len(),
        3,
        "the first group's request was already 60s old"
    );
}

#[test]
fn a_pressure_limit_holds_until_both_averages_are_under_it() {
    let fake = FakeHost::new();
    let limited = config("cpu-pressure = 25\n");
    // The long average alone, then the short average alone, over the limit still holds.
    for (avg10, avg60, admits) in [(10.0, 41.0, false), (30.0, 12.0, false), (24.0, 12.0, true)] {
        fake.set_pressure(avg10, avg60);
        let attempt = try_admit_in(&fake.host(), &limited, &run("nightly")).unwrap();
        assert_eq!(
            matches!(attempt, Attempt::Turn(_)),
            admits,
            "{avg10}/{avg60}: {attempt:?}"
        );
    }
}

#[test]
fn the_next_start_waits_for_the_report_then_the_provider_or_the_ceiling() {
    for (observed_at, admitted_at) in [(Some(5_000), 5_000), (None, 13_000)] {
        let fake = FakeHost::new();
        let configured = config("");
        let (first, _) = admitted(admit_quiet(&fake, &configured, &run("first")));

        fake.set_agents(&workspace(), Vec::new());
        fake.on_sleep(move |fake| {
            let at = fake.elapsed_ms();
            if at == 3_000 {
                // The launch commits its row, then reports.
                fake.set_agents(&workspace(), vec![launched("launch_a")]);
                first.report_launch(&workspace(), &AgentSessionId::from("launch_a"));
                // A verify retry reports again; the commit time must not move.
                first.report_launch(&workspace(), &AgentSessionId::from("launch_b"));
            }
            if Some(at) == observed_at {
                let mut adopted = launched("provider-session");
                adopted.launch_id = Some(AgentSessionId::from("launch_a"));
                fake.set_agents(&workspace(), vec![adopted]);
            }
        });
        fake.become_owner(2);
        let _second = loop {
            match try_admit_in(&fake.host(), &configured, &run("second")).unwrap() {
                Attempt::Turn(turn) => break turn,
                Attempt::Held(_) => fake.sleep(Duration::from_secs(1)),
            }
        };
        assert_eq!(
            fake.elapsed_ms(),
            admitted_at,
            "observed at {observed_at:?}"
        );
        assert_eq!(fake.tickets(), 1, "the released turn's ticket is gone");
    }
}

#[test]
fn a_launch_that_ended_or_vanished_passes_the_turn_on() {
    let reference = AgentSessionId::from("launch_a");
    assert!(!provider_reported(&[launched("launch_a")], &reference));
    let mut ended = launched("launch_a");
    ended.ended_at = Some(Timestamp::now());
    assert!(provider_reported(&[ended], &reference));
    assert!(provider_reported(
        &[AgentState {
            launch_id: Some(reference.clone()),
            ..agent("launch_a", AgentStatus::Failed)
        }],
        &reference
    ));
    assert!(provider_reported(&[], &reference));
    assert!(!provider_reported(
        &[launched("launch_a"), launched("launch_other")],
        &reference
    ));
}

#[test]
fn a_dropped_turn_and_a_dead_owner_both_release_the_next_run() {
    let fake = FakeHost::new();
    let configured = config("");
    let (dropped, _) = admitted(admit_quiet(&fake, &configured, &run("first")));
    drop(dropped);
    assert_eq!(fake.tickets(), 0, "an unreported turn removes its ticket");

    fake.become_owner(2);
    let (orphan, _) = admitted(admit_quiet(&fake, &configured, &run("second")));
    // The owner dies holding the turn: nothing runs its drop.
    std::mem::forget(orphan);
    fake.become_owner(3);
    let waiting = enqueue_as(&fake, 3, &run("third"));
    let admitted = std::fs::read_to_string(&waiting).unwrap();
    assert_eq!(
        step(&fake, &configured, &run("third"), &waiting).as_deref(),
        Some("queued: 1 start ahead")
    );
    assert_eq!(
        std::fs::read_to_string(&waiting).unwrap(),
        admitted,
        "a blocked revalidation writes nothing"
    );
    assert_eq!(
        read_ticket(&waiting).unwrap().unwrap().state,
        TicketState::Admitted
    );
    fake.kill(2);
    assert_eq!(step(&fake, &configured, &run("third"), &waiting), None);
    assert_eq!(fake.tickets(), 1);
}

#[test]
fn the_machine_cap_counts_open_agents_and_samples_every_five_seconds() {
    let fake = FakeHost::new();
    let capped = config("max-parallel-agents = 6\n");
    let other = WorkspaceId::from_project_root(Path::new("/other"));
    let mut ended = agent("ended", AgentStatus::Running);
    ended.ended_at = Some(Timestamp::now());
    let mut dead = agent("dead", AgentStatus::Running);
    dead.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "dead",
        u32::MAX,
        None,
    ));
    let mut provider_child = agent("provider-child", AgentStatus::Running);
    provider_child.parent_agent_id = Some("otter".into());
    fake.set_agents(
        &workspace(),
        vec![
            agent("otter", AgentStatus::Running),
            agent("asking", AgentStatus::Waiting),
            agent("resting", AgentStatus::Idle),
            agent("done", AgentStatus::Success),
            ended,
            dead,
            agent("launch_failed", AgentStatus::Failed),
            agent("errored-turn", AgentStatus::Failed),
            provider_child,
        ],
    );
    fake.set_agents(&other, vec![agent("fox", AgentStatus::Running)]);
    let held = limit_hold(fake.as_ref(), &capped, &run("nightly"), 0).unwrap();
    assert!(
        held.is_some(),
        "a live errored-turn agent keeps the machine cap full"
    );
    let held = held.unwrap();
    assert_eq!(held.text, "6 of 6 agents open (@otter, @asking, +4)");
    let mut automated_error = agent("errored-turn", AgentStatus::Failed);
    automated_error.automation = Some(crate::agents::Automation::Loop);
    fake.set_agents(&other, vec![automated_error]);
    assert_eq!(
        limit_hold(
            fake.as_ref(),
            &config("max-parallel-automation=1"),
            &run("nightly"),
            0,
        )
        .unwrap()
        .expect("an errored live automated agent keeps its slot")
        .kind,
        HoldKind::AutomationCap,
    );
    fake.set_agents(&other, Vec::new());
    admitted(try_admit_in(&fake.host(), &capped, &run("nightly")).unwrap());
    // The explicit machine/automation samples plus one admission sample, two workspaces each.
    assert_eq!(fake.agent_reads.load(Ordering::SeqCst), 6);
}

#[test]
fn a_cap_reason_truncates_the_agents_it_names() {
    let fake = FakeHost::new();
    fake.set_agents(
        &workspace(),
        ["a", "b", "c", "d"]
            .map(|id| agent(id, AgentStatus::Running))
            .map(|mut agent| {
                // A profile handle beside a differing name names both.
                if agent.agent_id.as_str() == "a" {
                    agent.profile = Some("coder".to_owned());
                }
                agent
            })
            .to_vec(),
    );
    let hold = limit_hold(
        fake.as_ref(),
        &config("max-parallel-agents = 3\n"),
        &run("nightly"),
        0,
    )
    .expect("sample")
    .expect("held");
    assert_eq!(hold.text, "4 of 3 agents open (@coder (@a), @b, +2)");
}

#[test]
fn an_unreadable_workspace_holds_the_run_and_names_it() {
    let fake = FakeHost::new();
    fake.rooms.lock().unwrap().insert(
        workspace().to_string(),
        Err("workspace ws_broken unreadable: torn log".to_owned()),
    );
    let hold = limit_hold(
        fake.as_ref(),
        &config("max-parallel-agents = 3\n"),
        &run("nightly"),
        0,
    )
    .expect("sample")
    .expect("held, never a short count");
    assert_eq!(
        hold.text,
        "cannot count open agents: workspace ws_broken unreadable: torn log"
    );
}

#[test]
fn queue_holds_count_the_in_scope_starts_ahead_across_owners() {
    // Admitted tickets share the queue when skipped starts take theirs behind a checking turn.
    let fake = FakeHost::new();
    let configured = config("");
    let tickets = [1, 2, 3].map(|pid| enqueue_as(&fake, pid, &run(&format!("task-{pid}"))));
    let step_for = |index: usize| {
        step(
            &fake,
            &configured,
            &run(&format!("task-{}", index + 1)),
            &tickets[index],
        )
    };
    let arriving = || {
        pass(
            fake.as_ref(),
            &configured,
            &run("task-4"),
            None,
            fake.now_ms(),
            &mut None,
        )
        .expect("pass")
        .hold()
        .map(|hold| hold.text)
    };
    assert_eq!(arriving().as_deref(), Some("queued: 3 starts ahead"));
    assert_eq!(step_for(2).as_deref(), Some("queued: 2 starts ahead"));
    assert_eq!(step_for(1).as_deref(), Some("queued: 1 start ahead"));
    assert_eq!(
        step_for(0).as_deref(),
        Some("queued: 1 start ahead"),
        "the starts behind it hold it too"
    );
    remove_ticket(&tickets[0]);
    assert_eq!(step_for(2).as_deref(), Some("queued: 1 start ahead"));
    remove_ticket(&tickets[2]);
    assert_eq!(step_for(1), None);
    assert_eq!(arriving().as_deref(), Some("queued: 1 start ahead"));
}

#[test]
fn a_configured_limit_this_host_cannot_read_fails_with_the_key_and_the_fix() {
    let fake = FakeHost::new();
    *fake.pressure.lock().unwrap() = Err("/proc/pressure/io: No such file".to_owned());
    assert_eq!(
        unreadable(fake.as_ref(), &config("max-parallel-agents = 2\n")),
        None
    );
    let problem = unreadable(fake.as_ref(), &config("io-pressure = 40\n")).expect("refused");
    assert!(problem.contains("`throttle.io-pressure`"), "{problem}");
    assert!(problem.contains("/proc/pressure/io"), "{problem}");
    assert!(problem.contains("psi=1"), "{problem}");
    let error = try_admit_in(&fake.host(), &config("io-pressure = 40\n"), &run("nightly"))
        .expect_err("a gated fire errors");
    assert!(error.to_string().contains("`throttle.io-pressure`"));
    assert_eq!(fake.tickets(), 0);

    *fake.memory.lock().unwrap() = Err("/proc/meminfo: not found".to_owned());
    let problem = unreadable(fake.as_ref(), &config("min-memory = \"8GB\"\n")).expect("refused");
    assert!(problem.contains("`throttle.min-memory`"), "{problem}");
}

#[test]
fn diagnostic_holds_read_distinct_write_paths_only_with_a_disk_floor() {
    let fake = FakeHost::new();
    *fake.disk.lock().unwrap() = 12_000_000_000;
    let mut machine = MachineConfig {
        throttle: config("min-disk = '20GB'\ncheck = 'exit 2'\n"),
        ..Default::default()
    };
    let entry: TaskEntry = toml::from_str("root = '/repo'\n").unwrap();
    let tasks = [("first", &entry), ("second", &entry)];
    assert_eq!(
        diagnostic_holds_in(fake.as_ref(), &machine, &tasks),
        [DiagnosticHold {
            hold: HoldKind::Disk,
            text: "free disk 12 GB < 20 GB at /repo".into(),
            disk_path: Some("/repo".into()),
        }]
    );
    assert_eq!(fake.disk_reads(), [PathBuf::from("/repo")]);
    *fake.disk.lock().unwrap() = 20_000_000_000;
    assert!(diagnostic_holds_in(fake.as_ref(), &machine, &tasks).is_empty());
    machine.throttle.min_disk = None;
    fake.disk_reads.lock().unwrap().clear();
    assert!(diagnostic_holds_in(fake.as_ref(), &machine, &tasks).is_empty());
    assert!(fake.disk_reads().is_empty());
    assert_eq!(fake.tickets(), 0);
    assert!(!fake.queue_lock().exists());
    assert!(fake.checked_groups().is_empty());
    assert!(!fake.check_cache().exists());
}

#[test]
fn diagnostic_agent_count_failures_require_a_configured_cap() {
    let fake = FakeHost::new();
    fake.rooms.lock().unwrap().insert(
        workspace().to_string(),
        Err("workspace ws_broken unreadable: torn log".into()),
    );
    let entry: TaskEntry = toml::from_str("root = '/repo'\n").unwrap();
    let mut machine = MachineConfig::default();
    assert!(diagnostic_holds_in(fake.as_ref(), &machine, &[("nightly", &entry)]).is_empty());
    assert_eq!(fake.agent_reads.load(Ordering::SeqCst), 0);
    for caps in ["max-parallel-agents = 2", "max-parallel-automation = 1"] {
        machine.throttle = config(caps);
        assert_eq!(
            diagnostic_holds_in(fake.as_ref(), &machine, &[("nightly", &entry)]),
            [DiagnosticHold {
                hold: HoldKind::Store,
                text: "cannot count open agents: workspace ws_broken unreadable: torn log".into(),
                disk_path: None,
            }]
        );
    }
    fake.set_agents(&workspace(), Vec::new());
    assert!(diagnostic_holds_in(fake.as_ref(), &machine, &[("nightly", &entry)]).is_empty());
    assert_eq!(fake.tickets(), 0);
    assert!(!fake.queue_lock().exists());
    assert!(fake.checked_groups().is_empty());
}

#[test]
fn memory_and_disk_floors_hold_below_the_floor_and_show_beside_the_reading() {
    let fake = FakeHost::new();
    let floors = config("min-memory = \"8GB\"\nmin-disk = \"20GB\"\n");
    *fake.memory.lock().unwrap() = Ok(3_000_000_000);
    let hold = limit_hold(fake.as_ref(), &floors, &run("nightly"), 0).unwrap();
    assert_eq!(hold.unwrap().text, "available memory 3 GB < 8 GB");
    *fake.memory.lock().unwrap() = Ok(9_000_000_000);
    *fake.disk.lock().unwrap() = 12_000_000_000;
    let hold = limit_hold(fake.as_ref(), &floors, &run("nightly"), 0).unwrap();
    assert_eq!(hold.unwrap().text, "free disk 12 GB < 20 GB at /repo");
    *fake.disk.lock().unwrap() = 20_000_000_000;
    assert_eq!(
        limit_hold(fake.as_ref(), &floors, &run("nightly"), 0).unwrap(),
        None
    );

    fake.set_pressure(2.4, 3.6);
    let mut mine = agent("fixer-1", AgentStatus::Running);
    mine.automation = Some(crate::agents::Automation::Loop);
    fake.set_agents(
        &workspace(),
        vec![agent("otter", AgentStatus::Running), mine],
    );
    let rows = readings_in(
        fake.as_ref(),
        &config("cpu-pressure = 60\nmax-parallel-agents = 6\nmax-parallel-automation = 2\n"),
        &run("nightly"),
    );
    assert_eq!(
        rows,
        [
            ("cpu pressure", "avg10 2% (limit 60%)".to_owned()),
            ("io pressure", "avg10 2%".to_owned()),
            ("memory pressure", "avg10 2%".to_owned()),
            ("memory", "9 GB available".to_owned()),
            ("disk", "20 GB free".to_owned()),
            ("open agents", "2 (limit max 6)".to_owned()),
            ("automated agents", "1 (limit max 2)".to_owned()),
        ]
    );
}

#[test]
fn a_compacting_agent_counts_toward_both_caps_throughout_its_window() {
    for capped in ["max-parallel-agents = 1\n", "max-parallel-automation = 1\n"] {
        let fake = FakeHost::new();
        let now = Timestamp::from_millisecond(i64::try_from(fake.now_ms()).unwrap()).unwrap();
        let compacting = |ago_secs: i64| AgentState {
            automation: Some(crate::agents::Automation::Loop),
            compacting_since: Some(now - jiff::SignedDuration::from_secs(ago_secs)),
            ..agent("otter", AgentStatus::Running)
        };
        fake.set_agents(&workspace(), vec![compacting(10)]);
        assert!(
            limit_hold(fake.as_ref(), &config(capped), &run("nightly"), 0)
                .unwrap()
                .is_some(),
            "{capped}"
        );
        fake.set_agents(
            &workspace(),
            vec![compacting(crate::agents::COMPACTING_WINDOW_SECS + 1)],
        );
        let hold = limit_hold(fake.as_ref(), &config(capped), &run("nightly"), 0)
            .unwrap()
            .unwrap_or_else(|| panic!("{capped}: a stale compaction counts"));
        assert!(
            hold.text.ends_with("agents open (@claude (@otter))"),
            "{}",
            hold.text
        );
    }
}

#[test]
fn a_corrupt_ticket_is_removed_and_the_next_run_is_admitted() {
    // A truncated write, and a waiting ticket an older binary left: no state decodes it.
    let legacy = serde_json::json!({
        "owner":{"pid":1,"start":null}, "task":"nightly", "root":"/repo",
        "checkout":"/repo", "enqueued_ms":1, "state":"waiting", "reason":null
    });
    for bytes in [b"{\"owner\":".to_vec(), legacy.to_string().into_bytes()] {
        let fake = FakeHost::new();
        let corrupt = enqueue_as(&fake, 1, &run("first"));
        std::fs::write(&corrupt, &bytes).unwrap();
        fake.become_owner(2);
        let (turn, _) = admitted(admit_quiet(&fake, &config(""), &run("second")));
        assert!(!corrupt.exists());
        assert_eq!(fake.tickets(), 1, "only the admitted turn is left");
        drop(turn);
        assert_eq!(fake.tickets(), 0);
    }
}

#[test]
fn an_existing_ticket_that_cannot_be_read_fails_admission() {
    let fake = FakeHost::new();
    let unreadable = enqueue_as(&fake, 1, &run("first"));
    std::fs::remove_file(&unreadable).unwrap();
    std::fs::create_dir(&unreadable).unwrap();
    fake.become_owner(2);
    let error = try_admit_in(&fake.host(), &config(""), &run("second"))
        .expect_err("an unreadable ticket may be a held turn");
    assert!(matches!(error, ThrottleError::Io { path, .. } if path == unreadable));
    assert_eq!(fake.tickets(), 1, "only the unreadable ticket is left");
}

#[test]
fn sweep_preserves_foreign_namespace_admitted_ticket() {
    let fake = FakeHost::new();
    let ticket = enqueue_as(&fake, 1, &run("first"));
    fake.mark_foreign(1);
    fake.become_owner(2);
    let attempt = try_admit_in(&fake.host(), &config(""), &run("second")).unwrap();
    assert!(matches!(attempt, Attempt::Held(_)));
    assert!(ticket.exists());
    assert_eq!(fake.tickets(), 1);
}

#[test]
fn try_admit_refuses_writing_ticket_when_host_maintenance_is_disallowed() {
    let fake = FakeHost::new();
    fake.set_allows_maintenance(false);
    let err = try_admit_in(&fake.host(), &config(""), &run("first"))
        .expect_err("foreign namespace must refuse writing a loop throttle ticket");
    assert!(matches!(err, ThrottleError::Unreadable(_)), "{err}");
    assert_eq!(fake.tickets(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn system_host_ticket_gate_refuses_foreign_pid_ns_and_allows_unstamped_pre_upgrade_room() {
    let current_ns = crate::proc::pid_namespace_id().expect("Linux PID namespace");
    let dir = tempfile::tempdir().unwrap();

    let seed_workspace = |name: &str, host_pid_ns: Option<String>| -> WorkspaceId {
        let project = dir.path().join(name);
        std::fs::create_dir_all(&project).unwrap();
        let resolved = crate::workspace::WorkspaceResolver::resolve(&project, None).unwrap();
        let paths = StatePaths::for_workspace(resolved.workspace_id.clone()).unwrap();
        let mut rec = crate::workspace::record::WorkspaceRecord::from_resolved(&resolved);
        rec.rimz_bin = Some(PathBuf::from("/usr/bin/rimz"));
        rec.host_pid_ns = host_pid_ns;
        crate::workspace::record::write(&paths, &rec).unwrap();
        resolved.workspace_id
    };

    let foreign_ws = seed_workspace("foreign", Some(format!("{current_ns}9")));
    let pre_upgrade_ws = seed_workspace("pre-upgrade", None);
    let host_ws = seed_workspace("host", Some(current_ns.to_owned()));

    assert!(
        SystemHost.is_foreign_pid_ns(&foreign_ws),
        "stamped foreign PID namespace must refuse loop throttle ticket"
    );
    assert!(
        !SystemHost.is_foreign_pid_ns(&pre_upgrade_ws),
        "unstamped pre-upgrade host room must admit loop throttle ticket"
    );
    assert!(
        !SystemHost.is_foreign_pid_ns(&host_ws),
        "matching host PID namespace must admit loop throttle ticket"
    );
}

fn login(name: &str) -> LoginName {
    name.parse().expect("login name")
}

#[test]
fn blocking_gate_retries_until_holds_clear_and_reports_hold_changes() {
    let configured = config("stagger = '2s'\ncheck = 'capacity'\nwait-timeout = '10s'\n");
    let fake = FakeHost::new();

    let (holder, _) = admitted(admit_quiet(&fake, &config(""), &run("first")));
    fake.set_agents(&workspace(), Vec::new());
    fake.on_sleep(move |fake| {
        let elapsed = fake.elapsed_ms();
        if elapsed == 1_500 {
            fake.set_agents(&workspace(), vec![launched("launch_a")]);
            holder.report_launch(&workspace(), &AgentSessionId::from("launch_a"));
        }
        if elapsed == 2_000 {
            let mut adopted = launched("provider-a");
            adopted.launch_id = Some(AgentSessionId::from("launch_a"));
            fake.set_agents(&workspace(), vec![adopted]);
        }
    });

    fake.become_owner(2);
    let groups = [(AgentKind::new_unchecked("claude"), Some(login("work")), 1)];
    let request = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "nightly",
        fire: None,
        automation_stamped: true,
    };
    let mut reported = Vec::new();
    let turn = admit_blocking_in(&fake.host(), &configured, &request, |k, s| {
        reported.push((k, s.to_owned()));
    })
    .expect("blocking gate must admit once queue and stagger clear");

    assert_eq!(
        fake.elapsed_ms(),
        3_500,
        "must retry across several polls until both queue and stagger clear"
    );
    assert_eq!(
        reported,
        vec![
            (HoldKind::Queue, "queued: 1 start ahead".to_owned()),
            (HoldKind::Stagger, "next start in 2s".to_owned()),
        ],
        "must report each hold change without spamming unchanged holds or stagger ticks"
    );
    assert_eq!(fake.checked_groups().len(), 1);
    drop(turn);
    assert_eq!(fake.tickets(), 0);
}

#[test]
fn blocking_gate_fails_at_wait_timeout_naming_the_last_hold() {
    let configured = config("wait-timeout = '3s'\n");
    let fake = FakeHost::new();
    let _holder = admitted(admit_quiet(&fake, &config(""), &run("first"))).0;

    fake.become_owner(2);
    let groups = [(AgentKind::new_unchecked("claude"), None, 1)];
    let request = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "",
        fire: None,
        automation_stamped: false,
    };
    let mut reported = Vec::new();
    let err = admit_blocking_in(&fake.host(), &configured, &request, |k, s| {
        reported.push((k, s.to_owned()));
    })
    .expect_err("must time out when hold never clears");

    assert_eq!(
        fake.elapsed_ms(),
        3_000,
        "giving up must wait the full wait-timeout bound"
    );
    assert!(
        matches!(
            &err,
            ThrottleError::TimedOut {
                waited,
                kind: HoldKind::Queue,
                hold,
            } if *waited == Duration::from_secs(3) && hold == "queued: 1 start ahead"
        ),
        "unexpected timeout error: {err:?}"
    );
    assert_eq!(err.to_string(), "start held for 3s: queued: 1 start ahead");
    assert_eq!(
        reported,
        vec![(HoldKind::Queue, "queued: 1 start ahead".to_owned())]
    );
    assert_eq!(
        fake.tickets(),
        1,
        "only the original holder's ticket remains"
    );
}

#[test]
fn blocking_gate_caps_check_timeout_at_remaining_budget() {
    let configured = config("check = 'capacity'\ncheck-timeout = '30s'\nwait-timeout = '3s'\n");
    let fake = FakeHost::new();
    let holder = Mutex::new(Some(
        admitted(admit_quiet(&fake, &config(""), &run("first"))).0,
    ));
    fake.on_sleep(move |fake| {
        if fake.elapsed_ms() == 2_000 {
            drop(holder.lock().unwrap().take());
        }
    });
    *fake.on_check.lock().unwrap() = Some(Box::new(|fake| {
        let timeout = *fake.check_timeouts.lock().unwrap().last().unwrap();
        fake.clock.fetch_add(duration_ms(timeout), Ordering::SeqCst);
        *fake.check_answer.lock().unwrap() = Ok((None, true));
    }));

    fake.become_owner(2);
    let groups = [(AgentKind::new_unchecked("claude"), None, 1)];
    let request = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "",
        fire: None,
        automation_stamped: true,
    };
    let mut reported = Vec::new();
    let err = admit_blocking_in(&fake.host(), &configured, &request, |k, s| {
        reported.push((k, s.to_owned()));
    })
    .expect_err("check cut at the bound must fail");

    assert_eq!(
        *fake.check_timeouts.lock().unwrap(),
        [Duration::from_secs(1)],
        "check timeout must be capped at the remaining wait budget"
    );
    assert_eq!(fake.elapsed_ms(), 3_000);
    assert_eq!(err.to_string(), "start held for 3s: wait deadline reached");
    assert_eq!(
        reported,
        vec![(HoldKind::Queue, "queued: 1 start ahead".to_owned())],
        "must not emit a separate hold line for the final deadline cut"
    );
    assert!(
        read_verdicts(fake.as_ref()).is_empty(),
        "a check cut at the bound must not cache an error"
    );
    assert_eq!(fake.tickets(), 0);
}

#[test]
fn blocking_gate_refuses_oversized_starts_at_once() {
    let configured = config("max-parallel-agents = 2\nwait-timeout = '4m'\n");
    let fake = FakeHost::new();
    let groups = [(AgentKind::new_unchecked("claude"), None, 3)];
    let request = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "",
        fire: None,
        automation_stamped: false,
    };
    let mut reported = Vec::new();
    let err = admit_blocking_in(&fake.host(), &configured, &request, |k, s| {
        reported.push((k, s.to_owned()));
    })
    .expect_err("oversized start must fail at once");

    assert!(matches!(err, ThrottleError::Oversized { .. }), "{err:?}");
    assert_eq!(fake.elapsed_ms(), 0, "Oversized must never sleep");
    assert!(reported.is_empty());
    assert_eq!(fake.tickets(), 0);
}

#[test]
fn automation_cap_applies_only_to_automation_stamped_starts() {
    let fake = FakeHost::new();
    let mut automated = agent("auto-1", AgentStatus::Running);
    automated.automation = Some(crate::agents::Automation::Loop);
    fake.set_agents(&workspace(), vec![automated]);

    let auto_cap = config("max-parallel-automation = 1\n");
    let mut stamped = run("stamped");
    stamped.automation_stamped = true;
    let mut unstamped = run("unstamped");
    unstamped.automation_stamped = false;

    let held = try_admit_in(&fake.host(), &auto_cap, &stamped).unwrap();
    assert!(
        matches!(held, Attempt::Held(ref h) if h.kind == HoldKind::AutomationCap),
        "stamped start must be held by max-parallel-automation: {held:?}"
    );
    let granted = try_admit_in(&fake.host(), &auto_cap, &unstamped).unwrap();
    assert!(
        matches!(granted, Attempt::Turn(_)),
        "unstamped start must bypass max-parallel-automation: {granted:?}"
    );
    drop(granted);

    let mut big_stamped = stamped.clone();
    big_stamped.groups[0].agents = 2;
    let mut big_unstamped = unstamped.clone();
    big_unstamped.groups[0].agents = 2;
    assert!(matches!(
        check_group_size(&auto_cap, &big_stamped),
        Err(ThrottleError::Oversized {
            key: "max-parallel-automation",
            ..
        })
    ));
    assert!(
        check_group_size(&auto_cap, &big_unstamped).is_ok(),
        "unstamped start must not fail Oversized on max-parallel-automation"
    );
    assert!(
        matches!(
            try_admit_in(&fake.host(), &auto_cap, &big_unstamped).unwrap(),
            Attempt::Turn(_)
        ),
        "unstamped multi-agent start must admit when only max-parallel-automation is set"
    );

    let agent_cap = config("max-parallel-agents = 1\n");
    let held = try_admit_in(&fake.host(), &agent_cap, &unstamped).unwrap();
    assert!(
        matches!(held, Attempt::Held(ref h) if h.kind == HoldKind::MachineCap),
        "unstamped start must still respect max-parallel-agents: {held:?}"
    );
    assert!(matches!(
        check_group_size(&agent_cap, &big_unstamped),
        Err(ThrottleError::Oversized {
            key: "max-parallel-agents",
            ..
        })
    ));

    let broken = FakeHost::new();
    broken.rooms.lock().unwrap().insert(
        workspace().to_string(),
        Err("workspace ws_broken unreadable".to_owned()),
    );
    let granted = try_admit_in(&broken.host(), &auto_cap, &unstamped).unwrap();
    assert!(
        matches!(granted, Attempt::Turn(_)),
        "unstamped start should not fail on unreadable workspace when only automation cap is set: {granted:?}"
    );
    assert_eq!(broken.agent_reads.load(Ordering::SeqCst), 0);
}

#[test]
fn blocking_gate_fails_at_once_on_check_error_and_holds_on_timeout() {
    let configured = config("check = 'capacity'\ncheck-timeout = '1s'\nwait-timeout = '5s'\n");
    let groups = [(AgentKind::new_unchecked("claude"), Some(login("work")), 1)];
    let request = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "nightly",
        fire: None,
        automation_stamped: true,
    };

    let fake = FakeHost::new();
    *fake.check_answer.lock().unwrap() = Ok((Some(2), false));
    *fake.check_stderr_line.lock().unwrap() = "boom".to_owned();
    let mut reported = Vec::new();
    let err = admit_blocking_in(&fake.host(), &configured, &request, |k, s| {
        reported.push((k, s.to_owned()));
    })
    .expect_err("exit 2 must fail at once");
    let msg = err.to_string();
    assert!(
        matches!(err, ThrottleError::CheckFailed { .. })
            && msg.contains("exit 2: boom")
            && msg.contains("[throttle] check"),
        "{err:?} ({msg})"
    );
    assert_eq!(fake.elapsed_ms(), 0, "must fail without sleeping");
    assert!(reported.is_empty(), "must not report hold");
    assert_eq!(fake.tickets(), 0, "must release ticket");

    let fake = FakeHost::new();
    *fake.check_answer.lock().unwrap() = Ok((None, true));
    let mut reported = Vec::new();
    let err = admit_blocking_in(&fake.host(), &configured, &request, |k, s| {
        reported.push((k, s.to_owned()));
    })
    .expect_err("timeout must hold until wait-timeout");
    assert!(
        matches!(
            &err,
            ThrottleError::TimedOut {
                kind: HoldKind::CheckFailed,
                ..
            }
        ),
        "timeout must remain a hold, got {err:?}"
    );
    assert_eq!(fake.elapsed_ms(), 5_000);
    assert_eq!(reported.len(), 1);
    assert_eq!(reported[0].0, HoldKind::CheckFailed);
    assert_eq!(fake.tickets(), 0);
}

#[test]
fn newer_verdict_for_same_kind_and_account_clears_doctor_error_across_tasks() {
    let configured = config("check = 'capacity'");
    let fake = FakeHost::new();

    let make_run = |task: &str| {
        let mut candidate = run(task);
        candidate.groups[0].account = Some(LoginName::default_login());
        candidate
    };

    *fake.check_answer.lock().unwrap() = Ok((Some(2), false));
    let nightly = make_run("nightly");
    assert!(matches!(
        check_groups(fake.as_ref(), &configured, &nightly).unwrap(),
        CheckGroups::Held(ref hold) if hold.kind == HoldKind::CheckFailed
    ));
    let errors = check_errors_in(fake.as_ref(), &configured);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("exit 2"), "{errors:?}");

    *fake.check_answer.lock().unwrap() = Ok((Some(0), false));
    let other = make_run("other");
    assert!(matches!(
        check_groups(fake.as_ref(), &configured, &other).unwrap(),
        CheckGroups::Allowed
    ));
    assert_eq!(fake.checked_groups().len(), 2);
    assert!(
        check_errors_in(fake.as_ref(), &configured).is_empty(),
        "a newer Room verdict for the same kind and account must clear the prior task's doctor error"
    );
    assert_eq!(
        read_verdicts(fake.as_ref()).len(),
        1,
        "verdict cache must keep one slot per (kind, account)"
    );
}

#[test]
fn verdict_cache_keys_on_task_and_fire_and_reads_legacy_origin() {
    let configured = config("check = 'capacity'");
    let fake = FakeHost::new();
    let fire_a = crate::ids::FireId::new(&crate::ids::TaskId::new());
    let fire_b = crate::ids::FireId::new(&crate::ids::TaskId::new());

    let make_run = |task: &str, fire: Option<crate::ids::FireId>| {
        let mut candidate = run(task);
        candidate.fire = fire;
        candidate.groups[0].account = Some(login("work"));
        candidate
    };

    *fake.check_answer.lock().unwrap() = Ok((Some(75), false));
    let first = make_run("nightly", None);
    assert!(matches!(
        check_groups(fake.as_ref(), &configured, &first).unwrap(),
        CheckGroups::Held(_)
    ));
    assert_eq!(fake.checked_groups().len(), 1);
    fake.clock.fetch_add(30_000, Ordering::SeqCst);
    assert!(matches!(
        check_groups(fake.as_ref(), &configured, &first).unwrap(),
        CheckGroups::Held(_)
    ));
    assert_eq!(
        fake.checked_groups().len(),
        1,
        "identical inputs within reuse window must reuse cached denial"
    );

    *fake.check_answer.lock().unwrap() = Ok((Some(0), false));
    let other_task = make_run("other", None);
    assert!(matches!(
        check_groups(fake.as_ref(), &configured, &other_task).unwrap(),
        CheckGroups::Allowed
    ));
    assert_eq!(
        fake.checked_groups().len(),
        2,
        "different task must not reuse nightly denial"
    );
    assert_eq!(read_verdicts(fake.as_ref()).len(), 1);

    *fake.check_answer.lock().unwrap() = Ok((Some(75), false));
    assert!(matches!(
        check_groups(fake.as_ref(), &configured, &first).unwrap(),
        CheckGroups::Held(_)
    ));
    assert_eq!(fake.checked_groups().len(), 3);
    let with_fire_a = make_run("nightly", Some(fire_a));
    assert!(matches!(
        check_groups(fake.as_ref(), &configured, &with_fire_a).unwrap(),
        CheckGroups::Held(_)
    ));
    assert_eq!(
        fake.checked_groups().len(),
        4,
        "different fire must not reuse fireless denial"
    );
    assert_eq!(read_verdicts(fake.as_ref()).len(), 1);
    assert!(matches!(
        check_groups(fake.as_ref(), &configured, &with_fire_a).unwrap(),
        CheckGroups::Held(_)
    ));
    assert_eq!(
        fake.checked_groups().len(),
        4,
        "same fire within reuse window must reuse its cached denial"
    );

    *fake.check_answer.lock().unwrap() = Ok((Some(0), false));
    let with_fire_b = make_run("nightly", Some(fire_b));
    assert!(matches!(
        check_groups(fake.as_ref(), &configured, &with_fire_b).unwrap(),
        CheckGroups::Allowed
    ));
    assert_eq!(
        fake.checked_groups().len(),
        5,
        "different fire id must not reuse fire_a denial"
    );
    assert_eq!(read_verdicts(fake.as_ref()).len(), 1);

    let legacy_cache = serde_json::json!([{
        "kind": "claude",
        "account": "work",
        "task": "nightly",
        "origin": "automated",
        "at_ms": fake.now_ms(),
        "outcome": "no_room",
        "detail": "claude/work: no capacity (your check)"
    }]);
    std::fs::write(
        fake.check_cache(),
        serde_json::to_vec(&legacy_cache).unwrap(),
    )
    .unwrap();
    let decoded = read_verdicts(fake.as_ref());
    assert_eq!(decoded.len(), 1);
    assert!(matches!(
        check_groups(fake.as_ref(), &configured, &first).unwrap(),
        CheckGroups::Held(ref hold) if hold.kind == HoldKind::Capacity
    ));
    assert_eq!(
        fake.checked_groups().len(),
        5,
        "legacy cache entry with origin key must decode and reuse cleanly"
    );
}

#[test]
fn blocking_gate_reruns_check_past_fresh_cached_error() {
    let configured = config("check = 'capacity'\ncheck-timeout = '5s'\nwait-timeout = '5s'\n");
    let fake = FakeHost::new();
    let fire = crate::ids::FireId::new(&crate::ids::TaskId::new());
    let groups = [(AgentKind::new_unchecked("claude"), Some(login("work")), 1)];
    let request = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "nightly",
        fire: Some(fire),
        automation_stamped: true,
    };

    *fake.check_answer.lock().unwrap() = Ok((Some(1), false));
    *fake.check_stderr_line.lock().unwrap() = "check broke".to_owned();
    let err = admit_blocking_in(&fake.host(), &configured, &request, |_, _| {})
        .expect_err("non-timeout check error must fail at once");
    assert!(
        matches!(err, ThrottleError::CheckFailed { ref detail } if detail.contains("exit 1: check broke")),
        "unexpected error: {err:?}"
    );
    assert_eq!(fake.checked_groups().len(), 1);
    assert_eq!(fake.elapsed_ms(), 0);
    assert_eq!(fake.tickets(), 0);
    let doctor_errors = check_errors_in(fake.as_ref(), &configured);
    assert_eq!(doctor_errors.len(), 1, "{doctor_errors:?}");
    assert!(
        doctor_errors[0].contains("exit 1: check broke"),
        "{doctor_errors:?}"
    );

    fake.clock.fetch_add(13_000, Ordering::SeqCst);
    *fake.check_answer.lock().unwrap() = Ok((Some(0), false));
    fake.check_stderr_line.lock().unwrap().clear();
    let mut reported = Vec::new();
    let turn = admit_blocking_in(&fake.host(), &configured, &request, |k, s| {
        reported.push((k, s.to_owned()));
    })
    .expect("repaired check must run again and admit the blocking start");
    assert_eq!(
        fake.checked_groups().len(),
        2,
        "blocking start must not reuse a cached non-timeout error"
    );
    assert!(reported.is_empty());
    assert!(
        check_errors_in(fake.as_ref(), &configured).is_empty(),
        "successful rerun must clear the cached doctor error"
    );
    drop(turn);
    assert_eq!(fake.tickets(), 0);
}

#[test]
fn admit_once_reuses_fresh_cached_check_error_refuses_oversized_and_honours_skip() {
    let configured = config(
        "check = 'capacity'\ncheck-timeout = '5s'\nwait-timeout = '5s'\nmax-parallel-agents = 1\n",
    );
    let fake = FakeHost::new();
    let groups = [(AgentKind::new_unchecked("claude"), Some(login("work")), 1)];
    let request = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "",
        fire: None,
        automation_stamped: true,
    };

    *fake.check_answer.lock().unwrap() = Ok((Some(1), false));
    *fake.check_stderr_line.lock().unwrap() = "check broke".to_owned();
    let err = admit_blocking_in(&fake.host(), &configured, &request, |_, _| {})
        .expect_err("initial blocking error must fail and populate cache");
    assert!(matches!(err, ThrottleError::CheckFailed { .. }), "{err:?}");
    assert_eq!(fake.checked_groups().len(), 1);

    fake.clock.fetch_add(13_000, Ordering::SeqCst);
    *fake.check_answer.lock().unwrap() = Ok((Some(0), false));
    fake.check_stderr_line.lock().unwrap().clear();
    let held = admit_once_in(&fake.host(), &configured, &request, false)
        .expect_err("admit_once must reuse the cached check error");
    assert!(
        matches!(
            held,
            ThrottleError::Held {
                kind: Some(HoldKind::CheckFailed),
                ref hold,
            } if hold.contains("exit 1: check broke")
        ),
        "admit_once must return Held(CheckFailed): {held:?}"
    );
    assert_eq!(
        fake.checked_groups().len(),
        1,
        "admit_once must not rerun the check inside CHECK_REUSE_MS"
    );
    assert_eq!(check_errors_in(fake.as_ref(), &configured).len(), 1);

    let big_groups = [(AgentKind::new_unchecked("claude"), Some(login("work")), 2)];
    let big_request = StartRequest {
        groups: &big_groups,
        ..request
    };
    let oversized = admit_once_in(&fake.host(), &configured, &big_request, false)
        .expect_err("oversized group must refuse rather than hold");
    assert!(
        matches!(
            oversized,
            ThrottleError::Oversized {
                agents: 2,
                cap: 1,
                ..
            }
        ),
        "{oversized:?}"
    );

    let skipped = admit_once_in(&fake.host(), &configured, &big_request, true)
        .expect("skip must pass cached holds and oversized caps");
    assert!(
        skipped.is_some(),
        "skip must still take its turn when the queue lock succeeds"
    );
    assert_eq!(fake.tickets(), 1);
    drop(skipped);
    assert_eq!(fake.tickets(), 0);
}

#[test]
fn blocking_gate_still_reuses_cached_denial_and_timeout() {
    let configured = config("check = 'capacity'\ncheck-timeout = '1s'\nwait-timeout = '2s'\n");
    let groups = [(AgentKind::new_unchecked("claude"), Some(login("work")), 1)];

    for (label, answer, expected_kind) in [
        ("exit 75 denial", Ok((Some(75), false)), HoldKind::Capacity),
        ("check timeout", Ok((None, true)), HoldKind::CheckFailed),
    ] {
        let fake = FakeHost::new();
        let fire = crate::ids::FireId::new(&crate::ids::TaskId::new());
        let request = StartRequest {
            root: Path::new("/repo"),
            checkout: Path::new("/repo"),
            groups: &groups,
            task: "nightly",
            fire: Some(fire),
            automation_stamped: true,
        };

        *fake.check_answer.lock().unwrap() = answer;
        let first =
            admit_blocking_in(&fake.host(), &configured, &request, |_, _| {}).expect_err(label);
        assert!(
            matches!(first, ThrottleError::TimedOut { kind, .. } if kind == expected_kind),
            "{label}: unexpected first error {first:?}"
        );
        assert_eq!(
            fake.checked_groups().len(),
            1,
            "{label}: polling inside wait-timeout must reuse the cached verdict"
        );
        assert_eq!(fake.tickets(), 0, "{label}");

        fake.clock.fetch_add(13_000, Ordering::SeqCst);
        *fake.check_answer.lock().unwrap() = Ok((Some(0), false));
        let second =
            admit_blocking_in(&fake.host(), &configured, &request, |_, _| {}).expect_err(label);
        assert!(
            matches!(second, ThrottleError::TimedOut { kind, .. } if kind == expected_kind),
            "{label}: unexpected second error {second:?}"
        );
        assert_eq!(
            fake.checked_groups().len(),
            1,
            "{label}: fresh cached verdict must be reused by the next blocking start"
        );
        assert_eq!(fake.tickets(), 0, "{label}");
    }
}

#[test]
fn exit_zero_ignores_stdout_and_non_zero_keeps_its_verdict() {
    let configured = config("check = 'capacity'");
    let cases = [
        ("empty", ""),
        ("account line", "account=backup\n"),
        ("malformed line", "not a directive\n"),
        ("repeated account", "account=backup\naccount=default\n"),
        ("mixed", "account=ghost\nextra noise\n"),
    ];
    let results: Vec<_> = cases
        .into_iter()
        .map(|(label, stdout)| {
            let fake = FakeHost::new();
            *fake.check_stdout.lock().unwrap() = Some(stdout.to_owned());
            let attempt = try_admit_in(&fake.host(), &configured, &run("first")).unwrap();
            let admitted = matches!(attempt, Attempt::Turn(_));
            (label, admitted)
        })
        .collect();
    assert_eq!(
        results,
        [
            ("empty", true),
            ("account line", true),
            ("malformed line", true),
            ("repeated account", true),
            ("mixed", true),
        ]
    );

    for stdout in ["account=backup\n", "not a directive\n"] {
        let fake = FakeHost::new();
        *fake.check_answer.lock().unwrap() = Ok((Some(75), false));
        *fake.check_stdout.lock().unwrap() = Some(stdout.to_owned());
        let attempt = try_admit_in(&fake.host(), &configured, &run("first")).unwrap();
        assert!(
            matches!(attempt, Attempt::Held(ref hold)
                if hold.kind == HoldKind::Capacity
                && hold.text == "claude: no capacity (your check)"),
            "exit 75 with stdout {stdout:?}: {attempt:?}"
        );

        let fake = FakeHost::new();
        *fake.check_answer.lock().unwrap() = Ok((Some(2), false));
        *fake.check_stdout.lock().unwrap() = Some(stdout.to_owned());
        *fake.check_stderr_line.lock().unwrap() = "boom".to_owned();
        let attempt = try_admit_in(&fake.host(), &configured, &run("first")).unwrap();
        assert!(
            matches!(attempt, Attempt::Held(ref hold)
                if hold.kind == HoldKind::CheckFailed
                && hold.text == "capacity check failing: claude exit 2: boom"),
            "exit 2 with stdout {stdout:?}: {attempt:?}"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let mut candidate = run("first");
    candidate.root = dir.path().to_owned();
    candidate.checkout = candidate.root.clone();
    let real = config("check = \"printf 'account=ghost\\nnot a directive\\n'\"");
    let timeout = real.check_timeout();
    let checked = SystemHost.check(&real, &candidate, &candidate.groups[0], timeout);
    let verdict = check_answer(checked, timeout);
    assert_eq!(
        verdict.answer,
        CheckAnswer::Room,
        "exit 0 with stdout must allow: {verdict:?}"
    );
}
