use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize};

use jiff::Timestamp;

use super::*;
use crate::pane::{RuntimeOwner, RuntimeOwnerKind};

type SleepHook = Box<dyn FnMut(&FakeHost) + Send>;
type HostHook = Box<dyn FnOnce(&FakeHost) + Send>;

/// A machine the test scripts: a queue in a tempdir, a clock that only
/// `sleep` moves, and readings the sleep hook may change as time passes.
pub(super) struct FakeHost {
    pub(super) dir: tempfile::TempDir,
    clock: AtomicU64,
    owner: Mutex<Owner>,
    dead: Mutex<Vec<u32>>,
    foreign: Mutex<Vec<u32>>,
    allows_maintenance: AtomicBool,
    pressure: Mutex<Result<Pressure, String>>,
    memory: Mutex<Result<u64, String>>,
    disk: Mutex<u64>,
    disk_reads: Mutex<Vec<PathBuf>>,
    pub(super) rooms: Mutex<BTreeMap<String, Result<Vec<AgentState>, String>>>,
    pub(super) audit_rooms: Mutex<BTreeMap<String, Result<Vec<AgentState>, String>>>,
    pub(super) agent_reads: AtomicUsize,
    pub(super) audit_reads: AtomicUsize,
    on_sleep: Mutex<Option<SleepHook>>,
    on_reservations_dir: Mutex<Option<HostHook>>,
    on_starts_path: Mutex<Option<HostHook>>,
    on_after_agents: Mutex<Option<HostHook>>,
    on_before_audit: Mutex<Option<HostHook>>,
}

impl FakeHost {
    pub(super) fn new() -> Arc<Self> {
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
            audit_rooms: Mutex::new(BTreeMap::new()),
            agent_reads: AtomicUsize::new(0),
            audit_reads: AtomicUsize::new(0),
            on_sleep: Mutex::new(None),
            on_reservations_dir: Mutex::new(None),
            on_starts_path: Mutex::new(None),
            on_after_agents: Mutex::new(None),
            on_before_audit: Mutex::new(None),
        })
    }

    /// The seam as the gate takes it.
    pub(super) fn host(self: &Arc<Self>) -> Arc<dyn Host> {
        Arc::clone(self) as Arc<dyn Host>
    }

    pub(super) fn set_now_ms(&self, now_ms: u64) {
        self.clock.store(now_ms, Ordering::SeqCst);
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

    /// Every path free disk was read at, in order.
    fn disk_reads(&self) -> Vec<PathBuf> {
        self.disk_reads.lock().unwrap().clone()
    }

    /// Become another process, as a second `rimz loop run` would be.
    pub(super) fn become_owner(&self, pid: u32) {
        self.owner.lock().unwrap().pid = pid;
    }

    pub(super) fn set_owner(&self, pid: u32, start: Option<String>) {
        *self.owner.lock().unwrap() = Owner { pid, start };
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

    pub(super) fn kill(&self, pid: u32) {
        self.dead.lock().unwrap().push(pid);
    }

    pub(super) fn mark_foreign(&self, pid: u32) {
        self.foreign.lock().unwrap().push(pid);
    }

    pub(super) fn set_allows_maintenance(&self, allowed: bool) {
        self.allows_maintenance.store(allowed, Ordering::SeqCst);
    }

    pub(super) fn set_agents(&self, workspace: &WorkspaceId, agents: Vec<AgentState>) {
        self.rooms
            .lock()
            .unwrap()
            .insert(workspace.to_string(), Ok(agents));
    }

    pub(super) fn set_audit_agents(&self, workspace: &WorkspaceId, agents: Vec<AgentState>) {
        self.audit_rooms
            .lock()
            .unwrap()
            .insert(workspace.to_string(), Ok(agents));
    }

    pub(super) fn on_reservations_dir(&self, hook: impl FnOnce(&FakeHost) + Send + 'static) {
        *self.on_reservations_dir.lock().unwrap() = Some(Box::new(hook));
    }

    pub(super) fn on_starts_path(&self, hook: impl FnOnce(&FakeHost) + Send + 'static) {
        *self.on_starts_path.lock().unwrap() = Some(Box::new(hook));
    }

    pub(super) fn on_after_agents(&self, hook: impl FnOnce(&FakeHost) + Send + 'static) {
        *self.on_after_agents.lock().unwrap() = Some(Box::new(hook));
    }

    pub(super) fn on_before_audit(&self, hook: impl FnOnce(&FakeHost) + Send + 'static) {
        *self.on_before_audit.lock().unwrap() = Some(Box::new(hook));
    }
}

impl Host for FakeHost {
    fn start_stamps(&self) -> PathBuf {
        self.dir.path().join("start-stamps.json")
    }

    fn now_ms(&self) -> u64 {
        self.clock.load(Ordering::SeqCst)
    }

    fn queue_dir(&self) -> PathBuf {
        self.dir.path().join("queue")
    }

    fn queue_lock(&self) -> PathBuf {
        self.dir.path().join("queue.lock")
    }

    fn launch_reservations_dir(&self) -> PathBuf {
        if let Some(hook) = self.on_reservations_dir.lock().unwrap().take() {
            hook(self);
        }
        self.dir.path().join("launch-reservations")
    }

    fn launch_starts_path(&self) -> PathBuf {
        let hook = self.on_starts_path.lock().unwrap().take();
        if let Some(hook) = hook {
            hook(self);
        }
        self.dir.path().join("launch-starts/starts.jsonl")
    }

    fn launch_starts_lock(&self) -> PathBuf {
        self.dir.path().join("launch-starts/starts.lock")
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
        let result = self
            .rooms
            .lock()
            .unwrap()
            .get(&workspace.to_string())
            .cloned()
            .unwrap_or_else(|| Ok(Vec::new()));
        if let Some(hook) = self.on_after_agents.lock().unwrap().take() {
            hook(self);
        }
        result
    }

    fn audit_agents(
        &self,
        workspace: &WorkspaceId,
        seat_ids: &HashSet<AgentSessionId>,
    ) -> Result<Vec<AgentState>, String> {
        if let Some(hook) = self.on_before_audit.lock().unwrap().take() {
            hook(self);
        }
        self.audit_reads.fetch_add(1, Ordering::SeqCst);
        let key = workspace.to_string();
        let rows = if let Some(entry) = self.audit_rooms.lock().unwrap().get(&key).cloned() {
            entry?
        } else {
            self.rooms
                .lock()
                .unwrap()
                .get(&key)
                .cloned()
                .unwrap_or_else(|| Ok(Vec::new()))?
        };
        Ok(rows
            .into_iter()
            .filter(|agent| agent.identity_ids().any(|id| seat_ids.contains(id)))
            .collect())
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

pub(super) fn workspace() -> WorkspaceId {
    WorkspaceId::from_project_root(Path::new("/repo"))
}

fn run(task: &str) -> Run {
    Run {
        task: task.to_owned(),
        root: PathBuf::from("/repo"),
        checkout: PathBuf::from("/repo"),
        disk: PathBuf::from("/repo"),
        workspace: workspace(),
        groups: vec![StartGroup {
            kind: AgentKind::new_unchecked("claude"),
            agents: 1,
        }],
        gives_up_ms: None,
        skip: false,
        automation_stamped: true,
        reservations: Vec::new(),
        limits: Vec::new(),
        exclude_launch: None,
    }
}

pub(super) fn agent(id: &str, status: AgentStatus) -> AgentState {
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
        Attempt::Admitted(AdmittedStart {
            turn: Some(turn), ..
        }) => (turn, None),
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
        matches!(next, Attempt::Admitted(_)),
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
    let Attempt::Admitted(AdmittedStart {
        turn: Some(turn), ..
    }) = try_admit_in(&fake.host(), &configured, &run("first")).unwrap()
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
        Attempt::Admitted(_)
    ));
}

#[test]
fn nonblocking_holds_leave_no_ticket() {
    let results: Vec<_> = ["queue", "limit"]
        .into_iter()
        .map(|case| {
            let fake = FakeHost::new();
            let mut configured = config("");
            let _holder = if case == "queue" {
                Some(admitted(admit_quiet(&fake, &config(""), &run("first"))).0)
            } else {
                None
            };
            if case == "limit" {
                configured.min_memory = Some("1GB".into());
                *fake.memory.lock().unwrap() = Ok(0);
            }
            let before = fake.tickets();
            let attempt = try_admit_in(&fake.host(), &configured, &run("next")).unwrap();
            let kind = match attempt {
                Attempt::Held(hold) => Some(hold.kind),
                _ => None,
            };
            (kind, fake.tickets() == before)
        })
        .collect();
    assert_eq!(
        results,
        [
            (Some(HoldKind::Queue), true),
            (Some(HoldKind::Memory), true),
        ]
    );
}

#[test]
fn admitted_turn_holds_queue_without_holding_the_queue_lock() {
    let fake = FakeHost::new();
    let attempt = try_admit_in(&fake.host(), &config(""), &run("first")).unwrap();
    assert!(matches!(attempt, Attempt::Admitted(_)), "{attempt:?}");
    let lock = WorkspaceLock::try_acquire(&fake.queue_lock()).unwrap();
    assert!(
        lock.is_some(),
        "an admitted turn must not keep the queue lock"
    );
    drop(lock);
    let paths = ticket_paths(&fake.queue_dir()).unwrap();
    assert_eq!(paths.len(), 1);
    assert_eq!(
        read_ticket(&paths[0]).unwrap().unwrap().state,
        TicketState::Admitted
    );
    let second = try_admit_in(&fake.host(), &config(""), &run("second")).unwrap();
    assert!(
        matches!(&second, Attempt::Held(hold) if hold.text == "queued: 1 start ahead"),
        "{second:?}"
    );
    assert_eq!(fake.tickets(), 1);
    drop(attempt);
    assert_eq!(fake.tickets(), 0);
}

#[test]
fn a_skipped_start_passes_a_live_turn_ahead_of_it() {
    let fake = FakeHost::new();
    let first = try_admit_in(&fake.host(), &config(""), &run("first")).unwrap();
    assert!(matches!(first, Attempt::Admitted(_)), "{first:?}");
    let mut second = run("second");
    second.skip = true;
    let skipped = try_admit_in(&fake.host(), &config(""), &second).unwrap();
    assert!(
        matches!(&skipped, Attempt::Admitted(_)),
        "the skipped start passed the live turn ahead of it: {skipped:?}"
    );
    assert_eq!(fake.tickets(), 2);
    drop(skipped);
    drop(first);
    assert_eq!(fake.tickets(), 0);
}

#[test]
fn try_admit_holds_when_wait_deadline_already_passed_and_skip_bypasses_it() {
    let fake = FakeHost::new();
    let configured = config("");

    let mut expired = run("expired");
    expired.gives_up_ms = Some(fake.now_ms());
    let attempt = try_admit_in(&fake.host(), &configured, &expired).unwrap();
    assert!(
        matches!(
            &attempt,
            Attempt::Held(hold)
                if hold.kind == HoldKind::Capacity
                    && hold.text == "wait deadline reached"
                    && hold.kinds == [AgentKind::new_unchecked("claude")]
        ),
        "{attempt:?}"
    );
    assert_eq!(fake.tickets(), 0);

    let mut skipped = expired.clone();
    skipped.skip = true;
    let granted = try_admit_in(&fake.host(), &configured, &skipped).unwrap();
    assert!(matches!(granted, Attempt::Admitted(_)), "{granted:?}");
    drop(granted);
    assert_eq!(fake.tickets(), 0);

    let mut live = run("live");
    live.gives_up_ms = Some(fake.now_ms() + 1);
    let granted = try_admit_in(&fake.host(), &configured, &live).unwrap();
    assert!(matches!(granted, Attempt::Admitted(_)), "{granted:?}");
    drop(granted);
    assert_eq!(fake.tickets(), 0);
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
            matches!(attempt, Attempt::Admitted(_)),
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
                Attempt::Admitted(AdmittedStart {
                    turn: Some(turn), ..
                }) => break turn,
                Attempt::Admitted(AdmittedStart { turn: None, .. }) => {
                    panic!("expected a turn")
                }
                Attempt::Held(_) => fake.sleep(Duration::from_secs(1)),
                Attempt::OverLimit { .. } => panic!("unexpected over-limit"),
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
    let held = try_admit_in(&fake.host(), &configured, &run("third")).unwrap();
    assert!(
        matches!(&held, Attempt::Held(hold) if hold.text == "queued: 1 start ahead"),
        "{held:?}"
    );
    assert_eq!(fake.tickets(), 1);
    fake.kill(2);
    let granted = try_admit_in(&fake.host(), &configured, &run("third")).unwrap();
    assert!(matches!(granted, Attempt::Admitted(_)), "{granted:?}");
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
    let fake = FakeHost::new();
    let configured = config("");
    let tickets = [1, 2, 3].map(|pid| enqueue_as(&fake, pid, &run(&format!("task-{pid}"))));
    fake.become_owner(4);
    let arriving = || match try_admit_in(&fake.host(), &configured, &run("task-4")).unwrap() {
        Attempt::Held(hold) => Some(hold.text),
        Attempt::Admitted(_) => None,
        Attempt::OverLimit { .. } => panic!("unexpected over-limit"),
    };
    assert_eq!(arriving().as_deref(), Some("queued: 3 starts ahead"));
    remove_ticket(&tickets[0]);
    assert_eq!(arriving().as_deref(), Some("queued: 2 starts ahead"));
    remove_ticket(&tickets[2]);
    assert_eq!(arriving().as_deref(), Some("queued: 1 start ahead"));
    remove_ticket(&tickets[1]);
    assert_eq!(arriving(), None);
    assert_eq!(fake.tickets(), 0);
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
        throttle: config("min-disk = '20GB'\n"),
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
        matches!(granted, Attempt::Admitted(_)),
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
            Attempt::Admitted(_)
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
        matches!(granted, Attempt::Admitted(_)),
        "unstamped start should not fail on unreadable workspace when only automation cap is set: {granted:?}"
    );
    assert_eq!(broken.agent_reads.load(Ordering::SeqCst), 0);
}

#[test]
fn admit_once_holds_refuses_oversized_and_honours_skip() {
    let configured = config("wait-timeout = '5s'\nmax-parallel-agents = 1\n");
    let fake = FakeHost::new();
    fake.set_agents(&workspace(), vec![agent("busy", AgentStatus::Running)]);
    let groups = [(AgentKind::new_unchecked("claude"), 1)];
    let request = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "",
        automation_stamped: true,
        reservations: &[],
        limits: &[],
        exclude_launch: None,
    };

    let held = admit_once_in(&fake.host(), &configured, &request, false)
        .expect_err("cap must hold one-shot admission");
    assert!(
        matches!(
            held,
            ThrottleError::Held {
                kind: Some(HoldKind::MachineCap),
                ref hold,
            } if hold.contains("1 of 1 agents open")
        ),
        "admit_once must return Held(MachineCap): {held:?}"
    );
    assert_eq!(fake.tickets(), 0);

    let big_groups = [(AgentKind::new_unchecked("claude"), 2)];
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

    let AdmitOutcome::Admitted(skipped) =
        admit_once_in(&fake.host(), &configured, &big_request, true)
            .expect("skip must pass cap holds and oversized caps")
    else {
        panic!("expected admitted outcome under skip");
    };
    assert!(
        skipped.turn.is_some(),
        "skip must still take its turn when the queue lock succeeds"
    );
    assert_eq!(fake.tickets(), 1);
    drop(skipped);
    assert_eq!(fake.tickets(), 0);
}

#[test]
fn try_admit_returns_turn_or_hold_enforces_deadline_and_propagates_hard_errors() {
    let configured = config("stagger = '2s'\nmax-parallel-agents = 2\n");
    let fake = FakeHost::new();
    let (holder, _) = admitted(admit_quiet(&fake, &config(""), &run("first")));
    fake.set_agents(&workspace(), Vec::new());
    fake.become_owner(2);

    let groups = [(AgentKind::new_unchecked("claude"), 1)];
    let request = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "nightly",
        automation_stamped: true,
        reservations: &[],
        limits: &[],
        exclude_launch: None,
    };

    let deadline = fake.now_ms() + 10_000;
    let held = try_admit_request(&fake.host(), &configured, &request, Some(deadline))
        .expect("queue hold must return AdmitOutcome::Held");
    assert!(
        matches!(
            held,
            AdmitOutcome::Held {
                kind: HoldKind::Queue,
                ref text,
            } if text == "queued: 1 start ahead"
        ),
        "expected queue hold, got: {held:?}"
    );

    fake.sleep(Duration::from_millis(1_500));
    fake.set_agents(&workspace(), vec![launched("launch_a")]);
    holder.report_launch(&workspace(), &AgentSessionId::from("launch_a"));
    fake.sleep(Duration::from_millis(500));
    let mut adopted = launched("provider-a");
    adopted.launch_id = Some(AgentSessionId::from("launch_a"));
    fake.set_agents(&workspace(), vec![adopted]);

    let staggered = try_admit_request(&fake.host(), &configured, &request, Some(deadline))
        .expect("stagger hold must return AdmitOutcome::Held");
    assert!(
        matches!(
            staggered,
            AdmitOutcome::Held {
                kind: HoldKind::Stagger,
                ref text,
            } if text == "next start in 2s"
        ),
        "expected stagger hold, got: {staggered:?}"
    );

    fake.sleep(Duration::from_millis(1_500));
    let expired = try_admit_request(&fake.host(), &configured, &request, Some(fake.now_ms()))
        .expect("elapsed give-up instant must return Capacity hold");
    assert!(
        matches!(
            expired,
            AdmitOutcome::Held {
                kind: HoldKind::Capacity,
                ref text,
            } if text == "wait deadline reached"
        ),
        "expected deadline hold, got: {expired:?}"
    );
    assert_eq!(
        fake.tickets(),
        0,
        "dropped expired turn must leave no ticket"
    );

    let granted = try_admit_request(&fake.host(), &configured, &request, Some(deadline))
        .expect("clear queue and stagger must grant a turn");
    let AdmitOutcome::Admitted(AdmittedStart {
        turn: Some(turn), ..
    }) = granted
    else {
        panic!("expected turn, got: {granted:?}");
    };
    assert_eq!(fake.tickets(), 1);
    drop(turn);
    assert_eq!(fake.tickets(), 0);

    let big_groups = [(AgentKind::new_unchecked("claude"), 3)];
    let big_request = StartRequest {
        groups: &big_groups,
        ..request
    };
    let oversized = try_admit_request(&fake.host(), &configured, &big_request, Some(deadline))
        .expect_err("oversized group must propagate ThrottleError::Oversized");
    assert!(
        matches!(oversized, ThrottleError::Oversized { .. }),
        "expected Oversized, got: {oversized:?}"
    );

    let psi_cfg = config("cpu-pressure = 80\n");
    *fake.pressure.lock().unwrap() = Err("no PSI".to_owned());
    let unreadable = try_admit_request(&fake.host(), &psi_cfg, &request, Some(deadline))
        .expect_err("unreadable PSI must propagate ThrottleError::Unreadable");
    assert!(
        matches!(unreadable, ThrottleError::Unreadable(_)),
        "expected Unreadable, got: {unreadable:?}"
    );
    assert_eq!(fake.tickets(), 0);
}

fn reservation_files(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            (!name.starts_with('.')).then_some(name)
        })
        .collect();
    names.sort();
    names
}

#[test]
fn try_admit_writes_reservations_with_ticket_skips_on_hold_and_drops_on_deadline() {
    let configured = config("max-parallel-agents = 1\n");
    let fake = FakeHost::new();
    let ws = workspace();
    let seats = [LaunchReservationSeat {
        seat_id: AgentSessionId::from("seat-auto-1"),
        workspace_id: ws.clone(),
        labels: vec!["heavy".to_owned()],
    }];
    let groups = [(AgentKind::new_unchecked("claude"), 1)];
    let request = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "nightly",
        automation_stamped: true,
        reservations: &seats,
        limits: &[],
        exclude_launch: None,
    };

    fake.set_agents(&ws, vec![agent("busy", AgentStatus::Running)]);
    let held = try_admit_request(
        &fake.host(),
        &configured,
        &request,
        Some(fake.now_ms() + 10_000),
    )
    .expect("cap must hold");
    assert!(matches!(
        held,
        AdmitOutcome::Held {
            kind: HoldKind::MachineCap,
            ..
        }
    ));
    assert_eq!(fake.tickets(), 0);
    assert!(
        reservation_files(&fake.launch_reservations_dir()).is_empty(),
        "throttle hold must write no launch reservation"
    );

    fake.set_agents(&ws, Vec::new());
    let expired = try_admit_request(&fake.host(), &configured, &request, Some(fake.now_ms()))
        .expect("elapsed deadline must hold");
    assert!(matches!(
        expired,
        AdmitOutcome::Held {
            kind: HoldKind::Capacity,
            ref text,
        } if text == "wait deadline reached"
    ));
    assert_eq!(fake.tickets(), 0, "deadline hold must unlink ticket");
    assert!(
        reservation_files(&fake.launch_reservations_dir()).is_empty(),
        "deadline hold must unlink launch reservation"
    );

    let AdmitOutcome::Admitted(admitted) = try_admit_request(
        &fake.host(),
        &configured,
        &request,
        Some(fake.now_ms() + 10_000),
    )
    .expect("clear cap must admit") else {
        panic!("expected admitted outcome");
    };
    assert_eq!(fake.tickets(), 1);
    assert_eq!(
        reservation_files(&fake.launch_reservations_dir()),
        vec!["seat-auto-1.json".to_owned()]
    );
    let guard = admitted
        .reservations
        .expect("labeled admit must return reservation guard");
    guard.commit().expect("commit");
    assert!(reservation_files(&fake.launch_reservations_dir()).is_empty());
    assert_eq!(fake.tickets(), 1, "releasing reservation keeps ticket");
    drop(admitted.turn);
    assert_eq!(fake.tickets(), 0);
}

#[test]
fn admit_once_with_skip_still_reserves_and_refuses_foreign_pid_ns() {
    let configured = config("max-parallel-agents = 1\n");
    let fake = FakeHost::new();
    let ws = workspace();
    fake.set_agents(&ws, vec![agent("busy", AgentStatus::Running)]);
    let seats = [LaunchReservationSeat {
        seat_id: AgentSessionId::from("seat-wf-skip"),
        workspace_id: ws,
        labels: vec!["gpu".to_owned()],
    }];
    let groups = [(AgentKind::new_unchecked("claude"), 2)];
    let labeled = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "wf",
        automation_stamped: true,
        reservations: &seats,
        limits: &[],
        exclude_launch: None,
    };

    let held = admit_once_in(&fake.host(), &configured, &labeled, false)
        .expect_err("non-skip oversized must refuse");
    assert!(matches!(held, ThrottleError::Oversized { .. }), "{held:?}");
    assert!(reservation_files(&fake.launch_reservations_dir()).is_empty());

    let AdmitOutcome::Admitted(skipped) = admit_once_in(&fake.host(), &configured, &labeled, true)
        .expect("skip-capacity must still admit and reserve")
    else {
        panic!("expected admitted outcome");
    };
    assert_eq!(
        reservation_files(&fake.launch_reservations_dir()),
        vec!["seat-wf-skip.json".to_owned()]
    );
    let guard = skipped
        .reservations
        .expect("skip-capacity labeled admit must return reservation guard");
    guard.commit().expect("commit");
    drop(skipped.turn);
    assert!(reservation_files(&fake.launch_reservations_dir()).is_empty());

    fake.set_allows_maintenance(false);
    let foreign_err = admit_once_in(&fake.host(), &configured, &labeled, true)
        .expect_err("skip-capacity must not swallow ForeignPidNamespace for labeled launch");
    assert!(
        matches!(
            foreign_err,
            ThrottleError::LaunchReservation(LaunchReservationErr::ForeignPidNamespace)
        ),
        "expected ForeignPidNamespace, got: {foreign_err:?}"
    );
    assert!(reservation_files(&fake.launch_reservations_dir()).is_empty());

    let unlabeled = StartRequest {
        reservations: &[],
        ..labeled
    };
    let AdmitOutcome::Admitted(unlabeled_skip) =
        admit_once_in(&fake.host(), &configured, &unlabeled, true)
            .expect("unlabeled skip-capacity still degrades when foreign PID ns blocks ticket")
    else {
        panic!("expected admitted outcome for unlabeled skip");
    };
    assert!(unlabeled_skip.turn.is_none());
    assert!(unlabeled_skip.reservations.is_none());
}

#[test]
fn concurrent_launch_reservations_racing_lock_keep_each_launchs_own_files() {
    let fake = FakeHost::new();
    let ws = workspace();
    let ready = std::sync::Barrier::new(2);
    let release_first = std::sync::Barrier::new(2);
    let seat_a = LaunchReservationSeat {
        seat_id: AgentSessionId::from("race-seat-a"),
        workspace_id: ws.clone(),
        labels: vec!["heavy".to_owned()],
    };
    let seat_b = LaunchReservationSeat {
        seat_id: AgentSessionId::from("race-seat-b"),
        workspace_id: ws,
        labels: vec!["heavy".to_owned()],
    };

    std::thread::scope(|scope| {
        let host_a = fake.host();
        let dir_a = fake.launch_reservations_dir();
        let ready_ref = &ready;
        let release_ref = &release_first;
        let first = scope.spawn(move || {
            let launch_reservations::ReserveOutcome::Reserved(guard) =
                launch_reservations::reserve_launch_seats_in(
                    &host_a,
                    std::slice::from_ref(&seat_a),
                    &[],
                    None,
                )
                .expect("first launch reserves")
            else {
                panic!("expected Reserved");
            };
            ready_ref.wait();
            assert_eq!(
                reservation_files(&dir_a),
                vec!["race-seat-a.json".to_owned(), "race-seat-b.json".to_owned()]
            );
            guard.commit().expect("commit");
            release_ref.wait();
        });

        let host_b = fake.host();
        let dir_b = fake.launch_reservations_dir();
        let second = scope.spawn(move || {
            let launch_reservations::ReserveOutcome::Reserved(guard) =
                launch_reservations::reserve_launch_seats_in(
                    &host_b,
                    std::slice::from_ref(&seat_b),
                    &[],
                    None,
                )
                .expect("second launch reserves")
            else {
                panic!("expected Reserved");
            };
            ready_ref.wait();
            release_ref.wait();
            assert_eq!(
                reservation_files(&dir_b),
                vec!["race-seat-b.json".to_owned()]
            );
            guard.commit().expect("commit");
        });

        first.join().unwrap();
        second.join().unwrap();
    });

    assert!(reservation_files(&fake.launch_reservations_dir()).is_empty());
}

#[test]
fn try_admit_and_admit_once_return_over_limit_without_writing_and_survive_skip() {
    let configured = config("max-parallel-agents = 2\n");
    let fake = FakeHost::new();
    let ws = workspace();
    let mut busy = agent("busy", AgentStatus::Running);
    busy.labels = ["gpu"].into_iter().map(str::to_owned).collect();
    fake.set_agents(&ws, vec![busy]);

    let seats = [LaunchReservationSeat {
        seat_id: AgentSessionId::from("seat-over-1"),
        workspace_id: ws,
        labels: vec!["gpu".to_owned()],
    }];
    let groups = [(AgentKind::new_unchecked("claude"), 1)];
    let limits = [LabelLimit {
        key: "gpu".to_owned(),
        max: 1,
        per: None,
    }];
    let request = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "wf",
        automation_stamped: true,
        reservations: &seats,
        limits: &limits,
        exclude_launch: None,
    };

    let auto_outcome = try_admit_request(
        &fake.host(),
        &configured,
        &request,
        Some(fake.now_ms() + 10_000),
    )
    .expect("try_admit over-limit must be Ok(OverLimit)");
    assert!(
        matches!(
            auto_outcome,
            AdmitOutcome::OverLimit {
                ref key,
                max: 1,
                per: None,
                count: 1,
            } if key == "gpu"
        ),
        "expected OverLimit from try_admit, got {auto_outcome:?}"
    );
    assert_eq!(fake.tickets(), 0, "over-limit must write no ticket");
    assert!(
        reservation_files(&fake.launch_reservations_dir()).is_empty(),
        "over-limit must write no reservation"
    );

    let wf_outcome = admit_once_in(&fake.host(), &configured, &request, false)
        .expect("admit_once over-limit must survive error folding");
    assert!(
        matches!(
            wf_outcome,
            AdmitOutcome::OverLimit {
                ref key,
                max: 1,
                per: None,
                count: 1,
            } if key == "gpu"
        ),
        "expected OverLimit from admit_once, got {wf_outcome:?}"
    );
    assert_eq!(fake.tickets(), 0);
    assert!(reservation_files(&fake.launch_reservations_dir()).is_empty());

    let tight_config = config("max-parallel-agents = 1\n");
    let skip_outcome = admit_once_in(&fake.host(), &tight_config, &request, true)
        .expect("skip-capacity must still enforce label limits");
    assert!(
        matches!(
            skip_outcome,
            AdmitOutcome::OverLimit {
                ref key,
                max: 1,
                per: None,
                count: 1,
            } if key == "gpu"
        ),
        "skip-capacity must never bypass label limits: {skip_outcome:?}"
    );
    assert_eq!(fake.tickets(), 0);
    assert!(reservation_files(&fake.launch_reservations_dir()).is_empty());
}

#[test]
fn concurrent_launches_racing_one_limit_admit_one_and_mark_loser_over_limit() {
    let fake = FakeHost::new();
    let ws = workspace();
    let start_race = std::sync::Barrier::new(2);
    let done = std::sync::Barrier::new(2);
    let seat_a = LaunchReservationSeat {
        seat_id: AgentSessionId::from("limit-race-a"),
        workspace_id: ws.clone(),
        labels: vec!["heavy".to_owned()],
    };
    let seat_b = LaunchReservationSeat {
        seat_id: AgentSessionId::from("limit-race-b"),
        workspace_id: ws,
        labels: vec!["heavy".to_owned()],
    };
    let limits = vec![LabelLimit {
        key: "heavy".to_owned(),
        max: 1,
        per: None,
    }];

    let outcomes = std::thread::scope(|scope| {
        let host_a = fake.host();
        let start_a = &start_race;
        let done_a = &done;
        let limits_a = &limits;
        let first = scope.spawn(move || {
            start_a.wait();
            let outcome = launch_reservations::reserve_launch_seats_in(
                &host_a,
                std::slice::from_ref(&seat_a),
                limits_a,
                None,
            )
            .expect("thread a outcome");
            done_a.wait();
            let won = matches!(outcome, launch_reservations::ReserveOutcome::Reserved(_));
            drop(outcome);
            won
        });

        let host_b = fake.host();
        let start_b = &start_race;
        let done_b = &done;
        let limits_b = &limits;
        let second = scope.spawn(move || {
            start_b.wait();
            let outcome = launch_reservations::reserve_launch_seats_in(
                &host_b,
                std::slice::from_ref(&seat_b),
                limits_b,
                None,
            )
            .expect("thread b outcome");
            done_b.wait();
            let won = matches!(outcome, launch_reservations::ReserveOutcome::Reserved(_));
            drop(outcome);
            won
        });

        [first.join().unwrap(), second.join().unwrap()]
    });

    assert_eq!(
        outcomes.into_iter().filter(|won| *won).count(),
        1,
        "exactly one racing launch must win a max=1 limit"
    );
    assert!(reservation_files(&fake.launch_reservations_dir()).is_empty());
}

#[test]
fn concurrent_launches_racing_windowed_limit_of_one_admit_one_and_mark_loser_over_limit() {
    let fake = FakeHost::new();
    let ws = workspace();
    let hour = Duration::from_secs(3_600);
    let start_race = std::sync::Barrier::new(2);
    let done = std::sync::Barrier::new(2);
    let seat_a = LaunchReservationSeat {
        seat_id: AgentSessionId::from("win-race-a"),
        workspace_id: ws.clone(),
        labels: vec!["heavy".to_owned()],
    };
    let seat_b = LaunchReservationSeat {
        seat_id: AgentSessionId::from("win-race-b"),
        workspace_id: ws.clone(),
        labels: vec!["heavy".to_owned()],
    };
    let limits = vec![LabelLimit {
        key: "heavy".to_owned(),
        max: 1,
        per: Some(hour),
    }];

    let outcomes = std::thread::scope(|scope| {
        let host_a = fake.host();
        let start_a = &start_race;
        let done_a = &done;
        let limits_a = &limits;
        let first = scope.spawn(move || {
            start_a.wait();
            let outcome = launch_reservations::reserve_launch_seats_in(
                &host_a,
                std::slice::from_ref(&seat_a),
                limits_a,
                None,
            )
            .expect("thread a outcome");
            done_a.wait();
            match outcome {
                launch_reservations::ReserveOutcome::Reserved(guard) => {
                    guard.commit().expect("commit winner");
                    Ok(())
                }
                launch_reservations::ReserveOutcome::OverLimit {
                    key,
                    max,
                    per,
                    count,
                } => Err((key, max, per, count)),
            }
        });

        let host_b = fake.host();
        let start_b = &start_race;
        let done_b = &done;
        let limits_b = &limits;
        let second = scope.spawn(move || {
            start_b.wait();
            let outcome = launch_reservations::reserve_launch_seats_in(
                &host_b,
                std::slice::from_ref(&seat_b),
                limits_b,
                None,
            )
            .expect("thread b outcome");
            done_b.wait();
            match outcome {
                launch_reservations::ReserveOutcome::Reserved(guard) => {
                    guard.commit().expect("commit winner");
                    Ok(())
                }
                launch_reservations::ReserveOutcome::OverLimit {
                    key,
                    max,
                    per,
                    count,
                } => Err((key, max, per, count)),
            }
        });

        [first.join().unwrap(), second.join().unwrap()]
    });

    let winners = outcomes.iter().filter(|res| res.is_ok()).count();
    let losers: Vec<_> = outcomes.into_iter().filter_map(Result::err).collect();
    assert_eq!(
        winners, 1,
        "exactly one racing launch must win a windowed max=1 limit"
    );
    assert_eq!(losers, vec![("heavy".to_owned(), 1, Some(hour), 1)]);
    assert!(reservation_files(&fake.launch_reservations_dir()).is_empty());

    let configured = config("max-parallel-agents = 2\n");
    let groups = [(AgentKind::new_unchecked("claude"), 1)];
    let third_seat = [LaunchReservationSeat {
        seat_id: AgentSessionId::from("win-race-c"),
        workspace_id: ws,
        labels: vec!["heavy".to_owned()],
    }];
    let request = StartRequest {
        root: Path::new("/repo"),
        checkout: Path::new("/repo"),
        groups: &groups,
        task: "wf",
        automation_stamped: true,
        reservations: &third_seat,
        limits: &limits,
        exclude_launch: None,
    };
    let third_auto = try_admit_request(
        &fake.host(),
        &configured,
        &request,
        Some(fake.now_ms() + 10_000),
    )
    .expect("try_admit windowed over-limit must be Ok(OverLimit)");
    assert!(
        matches!(
            third_auto,
            AdmitOutcome::OverLimit {
                ref key,
                max: 1,
                per: Some(window),
                count: 1,
            } if key == "heavy" && window == hour
        ),
        "committed winner start must block subsequent try_admit: {third_auto:?}"
    );
    let third_skip = admit_once_in(&fake.host(), &configured, &request, true)
        .expect("skip-capacity must still enforce windowed limits");
    assert!(
        matches!(
            third_skip,
            AdmitOutcome::OverLimit {
                ref key,
                max: 1,
                per: Some(window),
                count: 1,
            } if key == "heavy" && window == hour
        ),
        "skip-capacity must never bypass windowed limits: {third_skip:?}"
    );
    assert_eq!(fake.tickets(), 0);
    assert!(reservation_files(&fake.launch_reservations_dir()).is_empty());
}
