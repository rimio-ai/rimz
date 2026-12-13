use std::os::unix::net::UnixDatagram;
use std::sync::Mutex;
use std::time::Duration;

use super::*;
use crate::agents::lifecycle::TurnPhase;
use crate::agents::{
    AgentContext, AgentState, AgentStatus, AgentTurnError, LocalSessionObservation,
    LocalSessionProjection, LocalSessionState, PermissionMode, TurnErrorClass,
};
use crate::disk::parse_cache::FileStamp;
use crate::harness::park_notice::Continuation;
use crate::harness::stall_notice::unnoticed_stall;
use crate::ids::WorkspaceId;
use crate::pane::RuntimeOwnerKind;
use crate::sidebar::frame::assemble_frame;
use crate::store::run::{RunRecord, RunStatus};
use crate::store::snapshot::SidebarRow;
use crate::wakeup::events::{SidebarEvent, SidebarEventEnvelope};
use jiff::Timestamp;
use tracing_subscriber::layer::SubscriberExt;

#[test]
fn host_fold_counts_calls_on_only_the_calling_thread() {
    use crate::testkit::host_pass::{Counter, thread_counters};
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let state = StatePaths::under(workspace.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    state.ensure_dirs().unwrap();
    runtime.ensure_dirs().unwrap();
    let counts = thread_counters();
    counts.reset();
    let worker = std::thread::spawn(move || {
        HostInputs::fold(None, &mut RollupCursor::new(), &state, &runtime).unwrap();
        thread_counters()
    })
    .join()
    .unwrap();
    assert_eq!(worker.get(Counter::HostFold), 1);
    assert_eq!(counts.get(Counter::HostFold), 0);
}

#[test]
fn inspection_refolds_held_context_after_its_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let state = StatePaths::under(workspace.clone(), dir.path()).unwrap();
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
    state.ensure_dirs().unwrap();
    runtime.ensure_dirs().unwrap();
    let at = Timestamp::from_second(100).unwrap();
    let agent = crate::testkit::agent_state("claude", "held", at);
    crate::store::hibernate::record(
        &state,
        crate::store::hibernate::Entry {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_1"),
            scope: dir.path().join("scope"),
            provider_pid: 100,
            frozen_at: at,
            reclaimed_bytes: 0,
            anon_at_freeze: 0,
            step: 0,
            wake_error: None,
            stage: crate::store::hibernate::Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    let write_cost = |usd| {
        crate::store::agent_context::write(
            &runtime,
            "claude",
            "held",
            &AgentContext {
                cost: Some(crate::agents::AgentCost {
                    total_cost_usd: Some(usd),
                    ..Default::default()
                }),
                ..AgentContext::new("claude", at)
            },
            None,
            false,
        )
        .unwrap();
    };
    write_cost(1.0);
    let refreshed = enrich_with_refresh(
        SidebarSnapshot::build_with_agents(workspace, vec![agent], at),
        None,
        &state,
        &runtime,
        &InspectOptions {
            target: None,
            exclude: None,
            min_pane_cache_ms: None,
        },
        Arc::new(crate::config::MachineConfig::default()),
        |folded, _, _| {
            assert!(folded.agents[0].hibernation.is_some());
            assert_eq!(
                folded.agents[0]
                    .context
                    .as_ref()
                    .unwrap()
                    .cost
                    .as_ref()
                    .unwrap()
                    .total_cost_usd,
                Some(1.0)
            );
            write_cost(20.0);
            crate::sidebar::refresh::RefreshedLanes {
                spending: Default::default(),
                accounts: Default::default(),
                pr_states: Default::default(),
                branch_ci: Default::default(),
            }
        },
    );
    assert_eq!(
        refreshed.agents[0]
            .context
            .as_ref()
            .unwrap()
            .cost
            .as_ref()
            .unwrap()
            .total_cost_usd,
        Some(20.0),
        "the post-refresh fold must reread even held sidecars"
    );
}

#[test]
fn resolution_frame_folds_bound_and_lazy_panes_without_render_spine() {
    let dir = tempfile::tempdir().expect("runtime root");
    let workspace = WorkspaceId::from_project_root(std::path::Path::new("/repo/main"));
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).expect("runtime paths");
    let now = Timestamp::from_second(1_750_000_000).expect("fixed timestamp");
    let bound_pane = test_support::pane("bound", Some("claude"), Some("/repo/main"));
    let lazy_pane = test_support::pane("lazy", Some("codex"), Some("/repo/lazy"));
    let mut bound_agent = agent("claude", "sess-bound", now);
    bound_agent.pane = Some(bound_pane.clone());
    bound_agent.worktree_path = Some("/repo/main".to_owned());
    let snapshot = SidebarSnapshot::build_with_agents(workspace, vec![bound_agent], now);
    let frame = assemble_frame(vec![bound_pane, lazy_pane], 123, "rimz-test".to_owned());

    let snapshot = fold_resolution_frame(
        snapshot,
        frame,
        None,
        WiredAgentProjection {
            kinds: vec!["codex".to_owned()],
            default_models: std::collections::BTreeMap::new(),
            untracked: std::collections::BTreeMap::new(),
        },
        &runtime,
    );

    let bound = snapshot
        .agent_panes
        .iter()
        .find(|pane| pane.agent_id.as_deref() == Some("sess-bound"))
        .expect("bound pane");
    assert_eq!(bound.kind.as_str(), "claude");
    assert_eq!(bound.pane_id.raw(), "bound");
    let lazy = snapshot
        .agent_panes
        .iter()
        .find(|pane| pane.agent_id.is_none())
        .expect("sessionless pane");
    assert_eq!(lazy.kind.as_str(), "codex");
    assert_eq!(lazy.pane_id.raw(), "lazy");
    assert_eq!(snapshot.panes_produced_at_ms, Some(123));
    assert_eq!(snapshot.panes_observed_at_ms, Some(123));
    assert!(snapshot.providers.is_empty());
    assert!(snapshot.value_tally.is_none());
    assert!(snapshot.workspace_value_tally.is_none());
    assert!(snapshot.today_spend_live_usd.is_none());
    assert!(snapshot.worktree_roots.is_empty());
}

#[test]
fn resolution_frame_uses_rest_certificates_before_selecting_the_pane_owner() {
    let dir = tempfile::tempdir().expect("runtime root");
    let workspace = WorkspaceId::from_project_root(std::path::Path::new("/repo/main"));
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).expect("runtime paths");
    let older_at = Timestamp::from_second(1_750_000_000).expect("older timestamp");
    let error_at = Timestamp::from_second(1_750_000_001).expect("error timestamp");
    let newer_at = Timestamp::from_second(1_750_000_002).expect("newer timestamp");
    let live_pane = test_support::pane("shared", Some("codex"), Some("/repo/main"));
    let mut dead_owner = agent("codex", "dead-owner", older_at);
    dead_owner.pane = Some(live_pane.clone());
    dead_owner.worktree_path = Some("/repo/main".to_owned());
    let mut successor = agent("codex", "successor", newer_at);
    successor.status = AgentStatus::Success;
    successor.pane = Some(live_pane.clone());
    successor.worktree_path = Some("/repo/main".to_owned());
    let context = AgentContext {
        turn_error: Some(AgentTurnError {
            model: None,
            ended_turn: false,
            class: TurnErrorClass::PausedOverloaded,
            at: error_at,
            label: Some("server_overloaded".to_owned()),
            refill_at: None,
        }),
        ..AgentContext::new("codex", error_at)
    };
    crate::store::agent_context::write(&runtime, "codex", "dead-owner", &context, None, false)
        .expect("write rest certificate");
    let snapshot =
        SidebarSnapshot::build_with_agents(workspace, vec![dead_owner, successor], newer_at);
    let frame = assemble_frame(vec![live_pane], 123, "rimz-test".to_owned());

    let snapshot = fold_resolution_frame(
        snapshot,
        frame,
        None,
        WiredAgentProjection::default(),
        &runtime,
    );

    assert_eq!(snapshot.agent_panes.len(), 1);
    assert_eq!(
        snapshot.agent_panes[0].agent_id.as_deref(),
        Some("successor")
    );
}

#[test]
fn live_roster_keeps_pane_backed_full_sessions() {
    let now = Timestamp::now();
    let live_pane = test_support::pane("live", Some("claude"), Some("/repo/live"));
    let daemon_pane = test_support::pane("daemon", Some("codex"), Some("/repo/daemon"));
    let provisional_pane =
        test_support::pane("provisional", Some("codex"), Some("/repo/provisional"));
    let empty_pane = test_support::pane("empty", Some("codex"), Some("/repo/empty"));
    let wired_pane = test_support::pane("wired", Some("pi"), Some("/repo/wired"));
    let launched_pane = test_support::pane("launched", Some("codex"), Some("/repo/launched"));
    let mut live = agent("claude", "live", now);
    live.pane = Some(live_pane.clone());
    let unknown = agent("codex", "unknown", now);
    let mut daemon = agent("codex", "daemon", now);
    daemon.pane = Some(daemon_pane.clone());
    daemon.runtime_owner = Some(crate::store::runtime::current_process_owner(
        RuntimeOwnerKind::Daemon,
        "daemon",
    ));
    let mut paneless_daemon = agent("codex", "paneless-daemon", now);
    paneless_daemon.runtime_owner = Some(crate::store::runtime::current_process_owner(
        RuntimeOwnerKind::Daemon,
        "paneless-daemon",
    ));
    let mut child = agent("claude", "child", now);
    child.parent_agent_id = Some("live".into());
    let mut launched = agent("codex", "launched", now);
    launched.parent_agent_id = Some("live".into());
    launched.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    launched.launch_depth = Some(1);
    launched.pane = Some(launched_pane.clone());
    let mut provisional = agent("codex", "launch_abc", now);
    provisional.pane = Some(provisional_pane.clone());
    let mut empty = agent("codex", "", now);
    empty.pane = Some(empty_pane.clone());
    let mut snapshot = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(std::path::Path::new("/repo")),
        vec![
            live,
            unknown,
            daemon,
            paneless_daemon,
            child,
            launched,
            provisional,
            empty,
        ],
        now,
    );
    snapshot.wired_kinds.push("pi".to_owned());
    let snapshot = snapshot.with_live_panes(
        vec![
            live_pane,
            daemon_pane,
            provisional_pane,
            empty_pane,
            wired_pane,
            launched_pane,
        ],
        None,
    );

    let roster = live_roster_from_snapshot(&snapshot);

    assert_eq!(
        roster,
        [
            (AgentKind::new_unchecked("claude"), "live".into()),
            (AgentKind::new_unchecked("codex"), "daemon".into()),
            (AgentKind::new_unchecked("codex"), "launched".into()),
        ]
        .into_iter()
        .collect()
    );
}

fn agent(kind: &str, id: &str, now: Timestamp) -> AgentState {
    AgentState {
        status: AgentStatus::Running,
        ..crate::testkit::agent_state(kind, id, now)
    }
}

struct ProducerWaitRig {
    _dir: tempfile::TempDir,
    workspace: WorkspaceId,
    state: StatePaths,
    runtime: RuntimePaths,
    opts: ProduceOptions,
    config: Arc<crate::config::MachineConfig>,
    panes: Vec<crate::pane::PaneRef>,
    projection_state: AgentProjectionState,
    retained: HostInputs,
}

impl ProducerWaitRig {
    fn new(panes: Vec<crate::pane::PaneRef>) -> Self {
        let dir = tempfile::tempdir().expect("temp workspace root");
        let workspace = WorkspaceId::from_project_root(std::path::Path::new("/repo/main"));
        let state = StatePaths::under(workspace.clone(), &dir.path().join("state")).unwrap();
        let runtime = RuntimePaths::under(workspace.clone(), &dir.path().join("runtime")).unwrap();
        state.ensure_dirs().unwrap();
        runtime.ensure_dirs().unwrap();
        let session = "rimz-test".to_owned();
        let frame = assemble_frame(panes.clone(), 123, session.clone());
        let opts = ProduceOptions {
            mux: MuxName::Zellij,
            session_name: session.clone(),
            exclude: None,
            min_pane_cache_ms: None,
            min_roots_cache_ms: None,
            min_topology_produced_at_ms: None,
            hibernated_panes: HashSet::new(),
            agent_panes: HashSet::new(),
            diag: crate::diag::DiagSink::disabled(),
        };
        Self {
            _dir: dir,
            workspace,
            state,
            runtime,
            opts,
            config: Arc::new(crate::config::MachineConfig::default()),
            panes,
            projection_state: AgentProjectionState::default(),
            retained: HostInputs {
                frame: Arc::new(frame),
                projection: Arc::new(AgentProjectionPublication {
                    session_name: session,
                    ..Default::default()
                }),
            },
        }
    }

    fn seed_published_projection(&mut self, publication: AgentProjectionPublication) {
        crate::disk::atomic::write_temp_then_rename_cache(
            &self.runtime.agent_projection_path(),
            &publication,
        )
        .unwrap();
        self.projection_state = AgentProjectionState::seeded(Some(publication.clone()));
        self.retained.projection = Arc::new(publication);
    }

    fn set_panes(&mut self, panes: Vec<crate::pane::PaneRef>) {
        self.panes = panes.clone();
        self.retained.frame = Arc::new(assemble_frame(panes, 123, self.opts.session_name.clone()));
    }

    fn block_publish(&self) {
        let pub_path = self.runtime.agent_projection_path();
        if pub_path.is_file() {
            std::fs::remove_file(&pub_path).unwrap();
        }
        if !pub_path.is_dir() {
            std::fs::create_dir(&pub_path).unwrap();
        }
    }

    fn pass(
        &mut self,
        agents: Vec<AgentState>,
        observations: Vec<LocalSessionObservation>,
        now: Timestamp,
    ) -> SidebarSnapshot {
        let snapshot = SidebarSnapshot::build_with_agents(self.workspace.clone(), agents, now);
        let inputs = LocalSessionInputs::from_panes(&self.panes);
        let projection = AgentProjectionPublication {
            session_name: self.opts.session_name.clone(),
            wiring: WiredAgentProjection::default(),
            inputs,
            observations,
        };
        let workspace = apply_probed_projection(
            snapshot,
            &self.state,
            &self.runtime,
            &self.opts,
            Arc::clone(&self.config),
            projection,
            &mut self.projection_state,
            &mut self.retained,
        );
        crate::sidebar::enrich::project_local(workspace, Some(&self.retained.frame), None)
    }
}

fn default_stall_secs() -> u64 {
    u64::from(
        crate::config::MachineConfig::default()
            .agents
            .attention
            .stalled_after_secs
            .get(),
    )
}

fn fixed_epoch() -> Timestamp {
    Timestamp::from_second(1_750_000_000).expect("fixed timestamp")
}

fn kiro_durable_root(
    pane: &crate::pane::PaneRef,
    session_id: &str,
    now: Timestamp,
    stall: u64,
) -> AgentState {
    let last_hook = now - Duration::from_secs(stall + 120);
    let mut durable = agent("kiro", session_id, last_hook);
    durable.pane = Some(pane.clone());
    durable.worktree_path = Some("/repo/main".to_owned());
    durable.turn_started_at = Some(last_hook);
    durable.last_activity = last_hook;
    durable.last_seen = last_hook;
    durable.transcript_path = Some(format!("/kiro/public/{session_id}.jsonl"));
    durable
}

fn kiro_observation(
    session_id: &str,
    now: Timestamp,
    stall: u64,
    status: AgentStatus,
) -> LocalSessionObservation {
    let created_at = now - Duration::from_secs(stall + 200);
    let wait_at = now - Duration::from_secs(stall + 100);
    LocalSessionObservation {
        login: None,
        kind: AgentKind::new_unchecked("kiro"),
        session_id: AgentSessionId::from(session_id),
        workspace: PathBuf::from("/repo/main"),
        transcript_path: PathBuf::from(format!("/kiro/public/{session_id}.jsonl")),
        created_at,
        fresh_binding_at: None,
        first_event_at: Some(created_at),
        last_activity: wait_at,
        projection: LocalSessionProjection::Lifecycle(Box::new(LocalSessionState {
            status,
            phase: if status == AgentStatus::Waiting {
                TurnPhase::Idle
            } else {
                TurnPhase::Reasoning
            },
            latest_prompt: None,
            native_prompt_detail: Some("Which color?".to_owned()),
            waiting_since: (status == AgentStatus::Waiting).then_some(wait_at),
            usage: None,
        })),
    }
}

#[track_caller]
fn row_by_id<'a>(snapshot: &'a SidebarSnapshot, id: &str) -> &'a SidebarRow {
    snapshot
        .rows()
        .find(|row| row.id == id)
        .unwrap_or_else(|| panic!("row `{id}` missing from snapshot"))
}

#[track_caller]
fn agent_by_id<'a>(snapshot: &'a SidebarSnapshot, id: &str) -> &'a AgentState {
    snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == id)
        .unwrap_or_else(|| panic!("agent `{id}` missing from snapshot"))
}

#[test]
fn kiro_wait_answered_past_stall_window_restarts_silence_clock_from_producer_pass() {
    let stall = default_stall_secs();
    let at_wait = fixed_epoch();
    let at_answer = at_wait + Duration::from_secs(5);
    let pane = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let durable = kiro_durable_root(&pane, "kiro-session", at_wait, stall);
    let mut rig = ProducerWaitRig::new(vec![pane]);

    let wait_obs = kiro_observation("kiro-session", at_wait, stall, AgentStatus::Waiting);
    let wait_at = wait_obs.last_activity;
    let waiting = rig.pass(vec![durable.clone()], vec![wait_obs], at_wait);
    assert_eq!(
        row_by_id(&waiting, "kiro-session").status(),
        Some(AgentStatus::Waiting),
        "the open AskQuestion holds the row"
    );
    let open_sidecar = crate::store::agent_context::read_one(&rig.runtime, "kiro", "kiro-session")
        .expect("open wait writes wait_observed_at sidecar for live row");
    assert_eq!(open_sidecar.context.wait_observed_at, Some(wait_at));
    assert_eq!(open_sidecar.context.wait_released_at, None);

    // Once the Waiting observation disappears and no hook fires immediately.
    let answered = rig.pass(vec![durable.clone()], Vec::new(), at_answer);
    assert_eq!(
        (
            row_by_id(&answered, "kiro-session").status(),
            agent_by_id(&answered, "kiro-session").effective_status(answered.now),
        ),
        (Some(AgentStatus::Running), AgentStatus::Running),
        "(row, rollup) right after the answer, no hook since"
    );
    let sidecar = crate::store::agent_context::read_one(&rig.runtime, "kiro", "kiro-session")
        .expect("ended wait writes wait_released_at sidecar");
    assert_eq!(sidecar.context.wait_observed_at, None);
    assert_eq!(sidecar.context.wait_released_at, Some(at_answer));

    // The silence clock restarts at `at_answer`: still Running just before the
    // window lapses, then Failed once the full window elapses without a hook.
    let before_window = rig.pass(
        vec![durable.clone()],
        Vec::new(),
        at_answer + Duration::from_secs(stall - 1),
    );
    assert_eq!(
        row_by_id(&before_window, "kiro-session").status(),
        Some(AgentStatus::Running),
        "silence stays under the window until stall seconds after the release pass"
    );

    let at_window = rig.pass(
        vec![durable],
        Vec::new(),
        at_answer + Duration::from_secs(stall),
    );
    assert_eq!(
        row_by_id(&at_window, "kiro-session").status(),
        Some(AgentStatus::Failed),
        "silence stalls again once a full stall window passes after the release"
    );
}

#[test]
fn producer_pass_reads_updated_sidecar_through_parse_cache_when_wait_ends() {
    let stall = default_stall_secs();
    let at_wait = fixed_epoch();
    let at_answer = at_wait + Duration::from_secs(5);
    let pre_wait = at_wait - Duration::from_secs(stall + 100);
    let pane = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let durable = kiro_durable_root(&pane, "kiro-cached", at_wait, stall);
    let mut rig = ProducerWaitRig::new(vec![pane]);

    let existing = AgentContext {
        model_id: Some("claude-4".to_owned()),
        ..AgentContext::new("kiro", pre_wait)
    };
    crate::store::agent_context::write(&rig.runtime, "kiro", "kiro-cached", &existing, None, false)
        .unwrap();
    let wait_obs = kiro_observation("kiro-cached", at_wait, stall, AgentStatus::Waiting);
    let wait_at = wait_obs.last_activity;

    // Pass 1 records wait_observed_at while preserving existing fields and warms
    // the thread-local sidecar parse cache with the open-wait record.
    let waiting = rig.pass(vec![durable.clone()], vec![wait_obs], at_wait);
    assert_eq!(
        row_by_id(&waiting, "kiro-cached").status(),
        Some(AgentStatus::Waiting)
    );
    let during = agent_by_id(&waiting, "kiro-cached")
        .context
        .as_ref()
        .expect("context attached during open wait");
    assert_eq!(during.wait_observed_at, Some(wait_at));
    assert_eq!(during.wait_released_at, None);
    assert_eq!(during.model_id.as_deref(), Some("claude-4"));
    assert_eq!(during.observed_at, pre_wait);

    // Pass 2 runs on the same thread immediately: the atomic rename gives a new
    // inode/stamp so the parse cache misses and the same pass reads the release.
    let answered = rig.pass(vec![durable], Vec::new(), at_answer);
    assert_eq!(
        row_by_id(&answered, "kiro-cached").status(),
        Some(AgentStatus::Running),
        "same-pass fold must read the release stamp past the sidecar parse cache"
    );
    let attached = agent_by_id(&answered, "kiro-cached")
        .context
        .as_ref()
        .expect("context attached");
    assert_eq!(attached.wait_observed_at, None);
    assert_eq!(attached.wait_released_at, Some(at_answer));
    assert_eq!(attached.model_id.as_deref(), Some("claude-4"));
    assert_eq!(attached.observed_at, pre_wait);
}

#[test]
fn ended_wait_sidecar_lands_before_published_projection_drops_observation() {
    let stall = default_stall_secs();
    let at_wait = fixed_epoch();
    let at_answer = at_wait + Duration::from_secs(5);
    let pane = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let durable = kiro_durable_root(&pane, "kiro-ordered", at_wait, stall);

    // Ordering proof: observe the sidecar synchronously from inside the failing
    // `publish_if_changed` call via its existing `tracing::debug!` event, so
    // writing the sidecar after the publish fails this test.
    struct PublishOrder {
        runtime: RuntimePaths,
        seen: Arc<Mutex<Vec<Option<Timestamp>>>>,
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for PublishOrder {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            event.record(
                &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    if field.name() == "message"
                        && format!("{value:?}").contains("agent-projection publication failed")
                    {
                        let release = crate::store::agent_context::read_one(
                            &self.runtime,
                            "kiro",
                            "kiro-ordered",
                        )
                        .and_then(|record| record.context.wait_released_at);
                        self.seen.lock().unwrap().push(release);
                    }
                },
            );
        }
    }

    let mut blocked_rig = ProducerWaitRig::new(vec![pane.clone()]);
    blocked_rig.pass(
        vec![durable.clone()],
        vec![kiro_observation(
            "kiro-ordered",
            at_wait,
            stall,
            AgentStatus::Waiting,
        )],
        at_wait,
    );
    blocked_rig.block_publish();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(PublishOrder {
        runtime: blocked_rig.runtime.clone(),
        seen: Arc::clone(&seen),
    });
    tracing::subscriber::with_default(subscriber, || {
        blocked_rig.pass(vec![durable.clone()], Vec::new(), at_answer);
    });
    assert_eq!(
        *seen.lock().unwrap(),
        vec![Some(at_answer)],
        "wait_released_at must already be on disk when publish_if_changed runs"
    );

    // Passive-consumer proof: after a normal pass publishes the observation-free
    // projection, a consumer reading only published files sees Running, not Failed.
    let mut rig = ProducerWaitRig::new(vec![pane.clone()]);
    rig.pass(
        vec![durable.clone()],
        vec![kiro_observation(
            "kiro-ordered",
            at_wait,
            stall,
            AgentStatus::Waiting,
        )],
        at_wait,
    );
    rig.pass(vec![durable.clone()], Vec::new(), at_answer);
    let published = crate::sidebar::agent_projection::read_published(
        &rig.runtime,
        &rig.opts.session_name,
        &rig.panes,
    );
    assert!(
        published.local_sessions.is_empty(),
        "published projection dropped the ended wait"
    );
    let consumer_ws = crate::sidebar::consumer::fold_workspace(
        SidebarSnapshot::build_with_agents(rig.workspace.clone(), vec![durable], at_answer),
        Some(&rig.retained.frame),
        published,
        &rig.state,
        &rig.runtime,
        None,
    );
    let consumer =
        crate::sidebar::enrich::project_local(consumer_ws, Some(&rig.retained.frame), None);
    assert_eq!(
        row_by_id(&consumer, "kiro-ordered").status(),
        Some(AgentStatus::Running),
        "passive consumer reading the published projection must see the release stamp"
    );
}

#[test]
fn launched_kiro_child_open_wait_reads_waiting_and_ended_wait_restarts_stall_clock() {
    let stall = default_stall_secs();
    let stall_u32 = u32::try_from(stall).unwrap();
    let at_wait = fixed_epoch();
    let at_answer = at_wait + Duration::from_secs(5);
    let parent_pane = test_support::pane("1", Some("claude"), Some("/repo/main"));
    let child_pane = test_support::pane("2", Some("kiro-cli"), Some("/repo/main"));
    let mut parent = agent("claude", "parent-session", at_wait);
    parent.status = AgentStatus::Idle;
    parent.pane = Some(parent_pane.clone());
    parent.worktree_path = Some("/repo/main".to_owned());

    let mut child = kiro_durable_root(&child_pane, "kiro-child", at_wait, stall);
    child.name = Some("calm-lark".to_owned());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.prompt = Some("check".to_owned());

    let mut rig = ProducerWaitRig::new(vec![parent_pane, child_pane]);
    let mut run = RunRecord::new(
        rig.workspace.clone(),
        child.kind.clone(),
        PermissionMode::Auto,
        "check".to_owned(),
        "/repo/main".into(),
    );
    run.subagent = true;
    run.status = RunStatus::Running;
    run.agent_id = Some(child.agent_id.clone());
    run.agent_name = Some("calm-lark".to_owned());

    let wait_obs = kiro_observation("kiro-child", at_wait, stall, AgentStatus::Waiting);
    let wait_at = wait_obs.last_activity;

    // Pass 1: while the child's AskQuestion is open, the sidebar parent card,
    // the spawner's folded agents, and the detached helper's durable view all
    // read the child as waiting with no stall notice.
    let during_wait = rig.pass(vec![parent.clone(), child.clone()], vec![wait_obs], at_wait);
    let parent_during = row_by_id(&during_wait, "parent-session")
        .as_agent()
        .expect("parent card");
    let nested_during = parent_during
        .sub_agents
        .iter()
        .find(|entry| entry.id == "kiro-child")
        .expect("launched child nested under parent");
    let spawner_stall = unnoticed_stall(
        &run,
        &during_wait.agents,
        &crate::agents::ParkDemotion::default(),
        at_wait,
        stall_u32,
        60,
        |_| Continuation::Off,
    )
    .is_some();
    let mut helper_before = vec![parent.clone(), child.clone()];
    crate::store::agent_context::attach_rest_certificates(&rig.runtime, helper_before.iter_mut());
    let helper_stall = unnoticed_stall(
        &run,
        &helper_before,
        &crate::agents::ParkDemotion::default(),
        at_wait,
        stall_u32,
        60,
        |_| Continuation::Off,
    )
    .is_some();
    assert_eq!(
        (
            nested_during.status,
            nested_during.stalled,
            parent_during
                .delegated_wait
                .as_ref()
                .map(|wait| wait.child_id.as_str()),
            spawner_stall,
            helper_stall,
        ),
        (
            AgentStatus::Waiting,
            false,
            Some("kiro-child"),
            false,
            false,
        ),
        "open Kiro child wait must read waiting without stalling in sidebar, parent rollup, spawner, and helper"
    );
    assert_eq!(parent_during.status, AgentStatus::Waiting);
    assert_eq!(
        parent_during.delegated_wait.as_ref().map(|wait| wait.start),
        Some(crate::agents::DelegatedWaitStart::Refreshed(wait_at)),
    );

    // Pass 2: the child's observation disappears. Because the edge is read from
    // the observation list by `(kind, session_id)`, the sidecar is stamped anyway.
    let after_answer = rig.pass(vec![parent.clone(), child.clone()], Vec::new(), at_answer);
    assert_eq!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "kiro-child")
            .and_then(|record| record.context.wait_released_at),
        Some(at_answer),
        "ended wait on an unbound child observation still stamps the child sidecar"
    );

    // Helper view: durable rows plus sidecars, no local observations.
    let mut helper_after = vec![parent.clone(), child.clone()];
    crate::store::agent_context::attach_rest_certificates(&rig.runtime, helper_after.iter_mut());
    assert!(
        helper_after[1]
            .silent_child_for(
                &helper_after,
                &crate::agents::ParkDemotion::default(),
                at_answer,
                stall_u32,
                60,
            )
            .is_none(),
        "child is no longer silent right after its watched wait ended"
    );
    assert!(
        unnoticed_stall(
            &run,
            &helper_after,
            &crate::agents::ParkDemotion::default(),
            at_answer,
            stall_u32,
            60,
            |_| Continuation::Off,
        )
        .is_none(),
        "detached stall-notice helper queues no SubagentStalled after the release"
    );

    // Parent card's sidebar child entry also clears its stalled mark on the same pass.
    let parent_row = row_by_id(&after_answer, "parent-session")
        .as_agent()
        .expect("parent card");
    let nested = parent_row
        .sub_agents
        .iter()
        .find(|entry| entry.id == "kiro-child")
        .expect("launched child nested under parent");
    assert_eq!(nested.status, AgentStatus::Running);
    assert!(!nested.stalled);
    assert_eq!(nested.effective_quiet_since(), at_answer);

    // Silence resumes counting from `at_answer`: stalled at the window, and the
    // parent notice follows after the 60s mid-turn settle period.
    assert!(
        helper_after[1]
            .silent_child_for(
                &helper_after,
                &crate::agents::ParkDemotion::default(),
                at_answer + Duration::from_secs(stall),
                stall_u32,
                60,
            )
            .is_some(),
        "child reads stalled once a full stall window passes after the release"
    );
    assert!(
        unnoticed_stall(
            &run,
            &helper_after,
            &crate::agents::ParkDemotion::default(),
            at_answer + Duration::from_secs(stall),
            stall_u32,
            60,
            |_| Continuation::Off,
        )
        .is_none(),
        "mid-turn parent notice waits 60s past the stall window"
    );
    assert!(
        unnoticed_stall(
            &run,
            &helper_after,
            &crate::agents::ParkDemotion::default(),
            at_answer + Duration::from_secs(stall + 60),
            stall_u32,
            60,
            |_| Continuation::Off,
        )
        .is_some(),
        "child owes a parent notice once the stall window and 60s settle period pass after release"
    );
}

#[test]
fn launched_kiro_child_wait_rediscovered_after_missed_probe_reads_waiting() {
    let stall = default_stall_secs();
    let stall_u32 = u32::try_from(stall).unwrap();
    let t1 = fixed_epoch();
    let t2 = t1 + Duration::from_secs(5);
    let t3 = t2 + Duration::from_secs(5);
    let after_false_release_window = t2 + Duration::from_secs(stall + 60);
    let parent_pane = test_support::pane("1", Some("claude"), Some("/repo/main"));
    let child_pane = test_support::pane("2", Some("kiro-cli"), Some("/repo/main"));
    let mut parent = agent("claude", "parent-session", t1);
    parent.status = AgentStatus::Idle;
    parent.pane = Some(parent_pane.clone());
    parent.worktree_path = Some("/repo/main".to_owned());

    let mut child = kiro_durable_root(&child_pane, "kiro-child", t1, stall);
    child.name = Some("calm-lark".to_owned());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.prompt = Some("check".to_owned());

    let mut rig = ProducerWaitRig::new(vec![parent_pane, child_pane]);
    let mut run = RunRecord::new(
        rig.workspace.clone(),
        child.kind.clone(),
        PermissionMode::Auto,
        "check".to_owned(),
        "/repo/main".into(),
    );
    run.subagent = true;
    run.status = RunStatus::Running;
    run.agent_id = Some(child.agent_id.clone());
    run.agent_name = Some("calm-lark".to_owned());

    let wait_obs = kiro_observation("kiro-child", t1, stall, AgentStatus::Waiting);
    let wait_at = wait_obs.last_activity;

    // Pass 1: open wait observed at `wait_at`.
    rig.pass(
        vec![parent.clone(), child.clone()],
        vec![wait_obs.clone()],
        t1,
    );

    // Pass 2: discovery misses the wait for one pass in the probed workspace;
    // Rule 3 stamps a false release at `t2` and clears `wait_observed_at`.
    let during_miss = rig.pass(vec![parent.clone(), child.clone()], Vec::new(), t2);
    let nested_miss = row_by_id(&during_miss, "parent-session")
        .as_agent()
        .expect("parent card")
        .sub_agents
        .iter()
        .find(|entry| entry.id == "kiro-child")
        .expect("launched child nested under parent");
    assert_eq!(
        (nested_miss.status, nested_miss.stalled),
        (AgentStatus::Running, false)
    );
    assert!(
        unnoticed_stall(
            &run,
            &during_miss.agents,
            &crate::agents::ParkDemotion::default(),
            t2,
            stall_u32,
            60,
            |_| Continuation::Off,
        )
        .is_none(),
        "false release restarts the silence clock on the missed pass"
    );

    // Pass 3: discovery reports the same open wait at the same `wait_at`
    // (`wait_at < t2 < t3`). The child must read waiting again and never stall
    // even once the false release's silence window expires.
    let rediscovered = rig.pass(vec![parent.clone(), child.clone()], vec![wait_obs], t3);
    let parent_rediscovered = row_by_id(&rediscovered, "parent-session")
        .as_agent()
        .expect("parent card");
    let nested_rediscovered = parent_rediscovered
        .sub_agents
        .iter()
        .find(|entry| entry.id == "kiro-child")
        .expect("launched child nested under parent");
    let spawner_stall = unnoticed_stall(
        &run,
        &rediscovered.agents,
        &crate::agents::ParkDemotion::default(),
        after_false_release_window,
        stall_u32,
        60,
        |_| Continuation::Off,
    )
    .is_some();
    let mut helper_agents = vec![parent, child];
    crate::store::agent_context::attach_rest_certificates(&rig.runtime, helper_agents.iter_mut());
    let helper_stall = unnoticed_stall(
        &run,
        &helper_agents,
        &crate::agents::ParkDemotion::default(),
        after_false_release_window,
        stall_u32,
        60,
        |_| Continuation::Off,
    )
    .is_some();
    assert_eq!(
        (
            nested_rediscovered.status,
            nested_rediscovered.stalled,
            parent_rediscovered
                .delegated_wait
                .as_ref()
                .map(|wait| wait.child_id.as_str()),
            spawner_stall,
            helper_stall,
        ),
        (
            AgentStatus::Waiting,
            false,
            Some("kiro-child"),
            false,
            false,
        ),
        "rediscovered Kiro child wait after a missed probe must read waiting without stalling in sidebar, parent rollup, spawner, and helper"
    );
    assert_eq!(parent_rediscovered.status, AgentStatus::Waiting);
    assert_eq!(
        parent_rediscovered
            .delegated_wait
            .as_ref()
            .map(|wait| wait.start),
        Some(crate::agents::DelegatedWaitStart::Refreshed(wait_at)),
    );
}

#[test]
fn pass_without_ended_wait_edge_leaves_sidecar_bytes_untouched() {
    let stall = default_stall_secs();
    let t0 = fixed_epoch();
    let t1 = t0 + Duration::from_secs(5);
    let t2 = t1 + Duration::from_secs(5);
    let pane = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let waiting_agent = kiro_durable_root(&pane, "waiting-sess", t0, stall);
    let running_agent = kiro_durable_root(&pane, "running-sess", t0, stall);
    let mut rig = ProducerWaitRig::new(vec![pane]);

    let pre = AgentContext::new("kiro", t0 - Duration::from_secs(10));
    crate::store::agent_context::write(&rig.runtime, "kiro", "waiting-sess", &pre, None, false)
        .unwrap();
    crate::store::agent_context::write(&rig.runtime, "kiro", "running-sess", &pre, None, false)
        .unwrap();
    let wait_path = crate::store::agent_context::path_for(&rig.runtime, "kiro", "waiting-sess");
    let run_path = crate::store::agent_context::path_for(&rig.runtime, "kiro", "running-sess");
    let run_stamp = FileStamp::from_metadata(&std::fs::metadata(&run_path).unwrap());
    let wait_bytes = std::fs::read(&wait_path).unwrap();
    let run_bytes = std::fs::read(&run_path).unwrap();

    // Pass 1 (producer's first pass): waiting + running observations, plus a
    // rowless session (`no-sidecar-wait`). Only `waiting-sess` (live row + Waiting)
    // writes `wait_observed_at`; `running-sess` and rowless `no-sidecar-wait` stay
    // untouched.
    let waiting_obs = kiro_observation("waiting-sess", t0, stall, AgentStatus::Waiting);
    let waiting_at = waiting_obs.last_activity;
    rig.pass(
        vec![waiting_agent.clone(), running_agent.clone()],
        vec![
            waiting_obs.clone(),
            kiro_observation("no-sidecar-wait", t0, stall, AgentStatus::Waiting),
            kiro_observation("running-sess", t0, stall, AgentStatus::Running),
        ],
        t0,
    );
    let after_open =
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "waiting-sess").unwrap();
    assert_eq!(after_open.context.wait_observed_at, Some(waiting_at));
    assert_eq!(after_open.context.wait_released_at, None);
    let wait_stamp_after_open = FileStamp::from_metadata(&std::fs::metadata(&wait_path).unwrap());
    let wait_bytes_after_open = std::fs::read(&wait_path).unwrap();
    assert_ne!(wait_bytes_after_open, wait_bytes);
    assert_eq!(
        FileStamp::from_metadata(&std::fs::metadata(&run_path).unwrap()),
        run_stamp,
        "first pass must not rewrite existing non-waiting sidecar"
    );
    assert!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "no-sidecar-wait").is_none(),
        "first pass must not create a sidecar for a rowless waiting session"
    );

    // Pass 2: waiting sessions stay open at the same observation `last_activity`;
    // running session disappears. Rule 2 leaves `waiting-sess` byte- and stamp-identical.
    rig.pass(
        vec![waiting_agent.clone(), running_agent.clone()],
        vec![
            waiting_obs,
            kiro_observation("no-sidecar-wait", t1, stall, AgentStatus::Waiting),
        ],
        t1,
    );
    assert_eq!(
        FileStamp::from_metadata(&std::fs::metadata(&wait_path).unwrap()),
        wait_stamp_after_open,
        "a wait whose stored wait_observed_at already matches must not touch the sidecar"
    );
    assert_eq!(std::fs::read(&wait_path).unwrap(), wait_bytes_after_open);
    assert_eq!(
        FileStamp::from_metadata(&std::fs::metadata(&run_path).unwrap()),
        run_stamp,
        "a non-waiting observation disappearing must not touch the sidecar"
    );
    assert_eq!(std::fs::read(&run_path).unwrap(), run_bytes);
    assert!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "no-sidecar-wait").is_none(),
        "a rowless wait that stays open must not create a sidecar"
    );

    // Positive control on Pass 3: once the waiting observations end, both
    // waiting sessions get stamped (and `waiting-sess` clears `wait_observed_at`)
    // while the never-waited session stays untouched.
    rig.pass(vec![waiting_agent, running_agent], Vec::new(), t2);
    let released =
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "waiting-sess").unwrap();
    assert_eq!(released.context.wait_observed_at, None);
    assert_eq!(released.context.wait_released_at, Some(t2));
    assert_eq!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "no-sidecar-wait")
            .and_then(|record| record.context.wait_released_at),
        Some(t2)
    );
    assert_eq!(
        FileStamp::from_metadata(&std::fs::metadata(&run_path).unwrap()),
        run_stamp,
        "never-waited session remains untouched when other waits end"
    );
}

#[test]
fn wait_transitioning_from_waiting_to_running_observation_records_release() {
    let stall = default_stall_secs();
    let at_wait = fixed_epoch();
    let at_answer = at_wait + Duration::from_secs(5);
    let pane = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let durable = kiro_durable_root(&pane, "kiro-transition", at_wait, stall);
    let mut rig = ProducerWaitRig::new(vec![pane]);

    rig.pass(
        vec![durable.clone()],
        vec![kiro_observation(
            "kiro-transition",
            at_wait,
            stall,
            AgentStatus::Waiting,
        )],
        at_wait,
    );
    // Observation remains present but is no longer Waiting, with an old last_activity.
    let answered = rig.pass(
        vec![durable],
        vec![kiro_observation(
            "kiro-transition",
            at_wait,
            stall,
            AgentStatus::Running,
        )],
        at_answer,
    );
    assert_eq!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "kiro-transition")
            .and_then(|record| record.context.wait_released_at),
        Some(at_answer)
    );
    assert_eq!(
        row_by_id(&answered, "kiro-transition").status(),
        Some(AgentStatus::Running)
    );
}

#[test]
fn failed_wait_release_sidecar_write_warns_and_does_not_fail_producer_pass() {
    let stall = default_stall_secs();
    let at_wait = fixed_epoch();
    let at_answer = at_wait + Duration::from_secs(5);
    let pane = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let durable = kiro_durable_root(&pane, "kiro-err", at_wait, stall);
    let mut rig = ProducerWaitRig::new(vec![pane]);

    rig.pass(
        vec![durable.clone()],
        vec![kiro_observation(
            "kiro-err",
            at_wait,
            stall,
            AgentStatus::Waiting,
        )],
        at_wait,
    );

    // Block sidecar writes with a regular file where the sidecar directory belongs.
    std::fs::remove_dir_all(&rig.runtime.agent_context_dir).unwrap();
    std::fs::write(&rig.runtime.agent_context_dir, b"not a directory").unwrap();

    let logs = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(Arc::new(logs.reopen().unwrap()))
        .finish();
    let folded = tracing::subscriber::with_default(subscriber, || {
        rig.pass(vec![durable], Vec::new(), at_answer)
    });

    // The pass still completes and publishes the observation-free projection.
    assert!(
        folded.rows().any(|row| row.id == "kiro-err"),
        "failed sidecar write must not drop the pass or row"
    );
    assert!(
        crate::sidebar::agent_projection::read_published(
            &rig.runtime,
            &rig.opts.session_name,
            &rig.panes,
        )
        .local_sessions
        .is_empty()
    );
    let log_text = std::fs::read_to_string(logs.path()).unwrap();
    assert!(
        log_text.contains("WARN")
            && log_text.contains("session.wait_release")
            && log_text.contains("sidebar: failed to record wait release"),
        "expected structured warning for failed sidecar write, got:\n{log_text}"
    );
}

#[test]
fn seeded_waiting_publication_writes_no_sidecar_on_first_pass() {
    let stall = default_stall_secs();
    let at_prior = fixed_epoch();
    let at_restart = at_prior + Duration::from_secs(3600);
    let pane_a = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let pane_b = test_support::pane("2", Some("kiro-cli"), Some("/repo/main"));
    let with_sidecar = kiro_durable_root(&pane_a, "seeded-existing", at_restart, stall);
    let no_sidecar = kiro_durable_root(&pane_b, "seeded-missing", at_restart, stall);
    let mut rig = ProducerWaitRig::new(vec![pane_a, pane_b]);

    let pre = AgentContext::new("kiro", at_prior);
    crate::store::agent_context::write(&rig.runtime, "kiro", "seeded-existing", &pre, None, false)
        .unwrap();
    let existing_path =
        crate::store::agent_context::path_for(&rig.runtime, "kiro", "seeded-existing");
    let before_bytes = std::fs::read(&existing_path).unwrap();
    let before_stamp = FileStamp::from_metadata(&std::fs::metadata(&existing_path).unwrap());

    let seeded = AgentProjectionPublication {
        session_name: rig.opts.session_name.clone(),
        wiring: WiredAgentProjection::default(),
        inputs: LocalSessionInputs::from_panes(&rig.panes),
        observations: vec![
            kiro_observation("seeded-existing", at_prior, stall, AgentStatus::Waiting),
            kiro_observation("seeded-missing", at_prior, stall, AgentStatus::Waiting),
        ],
    };
    rig.seed_published_projection(seeded);

    let first = rig.pass(vec![with_sidecar, no_sidecar], Vec::new(), at_restart);
    assert_eq!(
        row_by_id(&first, "seeded-existing").status(),
        Some(AgentStatus::Failed),
        "first pass after restart must not stamp a release from a disk-seeded publication"
    );
    assert_eq!(std::fs::read(&existing_path).unwrap(), before_bytes);
    assert_eq!(
        FileStamp::from_metadata(&std::fs::metadata(&existing_path).unwrap()),
        before_stamp
    );
    assert!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "seeded-missing").is_none(),
        "first pass after restart must not create a sidecar from a disk-seeded publication"
    );
}

#[test]
fn blocked_publish_stamps_ended_wait_once_without_restamping_later_passes() {
    let stall = default_stall_secs();
    let at_wait = fixed_epoch();
    let at_answer = at_wait + Duration::from_secs(5);
    let at_later = at_answer + Duration::from_secs(10);
    let pane = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let durable = kiro_durable_root(&pane, "kiro-blocked-after", at_wait, stall);
    let mut rig = ProducerWaitRig::new(vec![pane]);

    rig.pass(
        vec![durable.clone()],
        vec![kiro_observation(
            "kiro-blocked-after",
            at_wait,
            stall,
            AgentStatus::Waiting,
        )],
        at_wait,
    );
    rig.block_publish();

    rig.pass(vec![durable.clone()], Vec::new(), at_answer);
    let sidecar_path =
        crate::store::agent_context::path_for(&rig.runtime, "kiro", "kiro-blocked-after");
    let after_release_bytes = std::fs::read(&sidecar_path).unwrap();
    let after_release_stamp = FileStamp::from_metadata(&std::fs::metadata(&sidecar_path).unwrap());
    assert_eq!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "kiro-blocked-after")
            .and_then(|record| record.context.wait_released_at),
        Some(at_answer)
    );

    // Next pass with publishing still blocked must not move the stamp or rewrite bytes.
    rig.pass(vec![durable.clone()], Vec::new(), at_later);
    assert_eq!(
        std::fs::read(&sidecar_path).unwrap(),
        after_release_bytes,
        "pass after the release pass must leave sidecar bytes untouched even while publish fails"
    );
    assert_eq!(
        FileStamp::from_metadata(&std::fs::metadata(&sidecar_path).unwrap()),
        after_release_stamp
    );

    // Once the stall window elapses from `at_answer`, the row stalls even if publish stays blocked.
    let stalled = rig.pass(
        vec![durable],
        Vec::new(),
        at_answer + Duration::from_secs(stall),
    );
    assert_eq!(
        row_by_id(&stalled, "kiro-blocked-after").status(),
        Some(AgentStatus::Failed)
    );
}

#[test]
fn blocked_publish_while_wait_opens_still_stamps_release_when_wait_ends() {
    let stall = default_stall_secs();
    let at_wait = fixed_epoch();
    let at_answer = at_wait + Duration::from_secs(5);
    let pane = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let durable = kiro_durable_root(&pane, "kiro-blocked-open", at_wait, stall);
    let mut rig = ProducerWaitRig::new(vec![pane]);

    rig.block_publish();
    let waiting = rig.pass(
        vec![durable.clone()],
        vec![kiro_observation(
            "kiro-blocked-open",
            at_wait,
            stall,
            AgentStatus::Waiting,
        )],
        at_wait,
    );
    assert_eq!(
        row_by_id(&waiting, "kiro-blocked-open").status(),
        Some(AgentStatus::Waiting)
    );

    let answered = rig.pass(vec![durable], Vec::new(), at_answer);
    assert_eq!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "kiro-blocked-open")
            .and_then(|record| record.context.wait_released_at),
        Some(at_answer),
        "a wait watched while publishing failed must still stamp on answer"
    );
    assert_eq!(
        row_by_id(&answered, "kiro-blocked-open").status(),
        Some(AgentStatus::Running)
    );
}

#[test]
fn unprobed_workspace_neither_stamps_nor_carries_watched_waits() {
    let stall = default_stall_secs();
    let t0 = fixed_epoch();
    let t1 = t0 + Duration::from_secs(5);
    let t2 = t1 + Duration::from_secs(5);
    let t3 = t2 + Duration::from_secs(5);
    let t4 = t3 + Duration::from_secs(5);
    let kiro_main = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let claude_main = test_support::pane("2", Some("claude"), Some("/repo/main"));
    let kiro_other = test_support::pane("3", Some("kiro-cli"), Some("/repo/other"));

    let with_sidecar = kiro_durable_root(&kiro_main, "unprobed-existing", t0, stall);
    let no_sidecar = kiro_durable_root(&kiro_main, "unprobed-missing", t0, stall);
    let mut rig = ProducerWaitRig::new(vec![kiro_main.clone()]);

    let pre = AgentContext::new("kiro", t0 - Duration::from_secs(10));
    crate::store::agent_context::write(
        &rig.runtime,
        "kiro",
        "unprobed-existing",
        &pre,
        None,
        false,
    )
    .unwrap();
    let existing_path =
        crate::store::agent_context::path_for(&rig.runtime, "kiro", "unprobed-existing");
    let missing_path =
        crate::store::agent_context::path_for(&rig.runtime, "kiro", "unprobed-missing");

    // Pass 1: `(kiro, /repo/main)` is probed with two open waits for live rows
    // (one with an unnormalized workspace path to verify lexical normalization
    // matches). Rule 1 records `wait_observed_at` on both sidecars.
    let mut existing_obs = kiro_observation("unprobed-existing", t0, stall, AgentStatus::Waiting);
    let wait_at_0 = existing_obs.last_activity;
    existing_obs.workspace = PathBuf::from("/repo/main/.");
    rig.pass(
        vec![with_sidecar.clone(), no_sidecar.clone()],
        vec![
            existing_obs,
            kiro_observation("unprobed-missing", t0, stall, AgentStatus::Waiting),
        ],
        t0,
    );
    assert_eq!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "unprobed-existing")
            .and_then(|record| record.context.wait_observed_at),
        Some(wait_at_0)
    );
    assert_eq!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "unprobed-missing")
            .and_then(|record| record.context.wait_observed_at),
        Some(wait_at_0)
    );
    let after_pass1_existing_bytes = std::fs::read(&existing_path).unwrap();
    let after_pass1_existing_stamp =
        FileStamp::from_metadata(&std::fs::metadata(&existing_path).unwrap());
    let after_pass1_missing_bytes = std::fs::read(&missing_path).unwrap();
    let after_pass1_missing_stamp =
        FileStamp::from_metadata(&std::fs::metadata(&missing_path).unwrap());

    // Pass 2: `(kiro, /repo/main)` is no longer probed (only another kind in
    // `/repo/main` and a Kiro pane in `/repo/other` remain). Neither wait is
    // stamped or cleared.
    rig.set_panes(vec![claude_main, kiro_other]);
    rig.pass(
        vec![with_sidecar.clone(), no_sidecar.clone()],
        Vec::new(),
        t1,
    );
    assert_eq!(
        std::fs::read(&existing_path).unwrap(),
        after_pass1_existing_bytes,
        "unprobed workspace must leave existing sidecar bytes untouched"
    );
    assert_eq!(
        FileStamp::from_metadata(&std::fs::metadata(&existing_path).unwrap()),
        after_pass1_existing_stamp
    );
    assert_eq!(
        std::fs::read(&missing_path).unwrap(),
        after_pass1_missing_bytes,
        "unprobed workspace must leave sidecar created on pass 1 untouched"
    );
    assert_eq!(
        FileStamp::from_metadata(&std::fs::metadata(&missing_path).unwrap()),
        after_pass1_missing_stamp
    );

    // Pass 3: `(kiro, /repo/main)` returns to inputs with the waits already gone
    // and the watched-wait memory empty. Rule 4 clears `wait_observed_at` on both
    // without stamping `wait_released_at`.
    rig.set_panes(vec![kiro_main]);
    rig.pass(
        vec![with_sidecar.clone(), no_sidecar.clone()],
        Vec::new(),
        t2,
    );
    let cleared_existing =
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "unprobed-existing").unwrap();
    assert_eq!(cleared_existing.context.wait_observed_at, None);
    assert_eq!(
        cleared_existing.context.wait_released_at, None,
        "waits dropped when their workspace left inputs must not stamp a release when it returns"
    );
    let cleared_missing =
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "unprobed-missing").unwrap();
    assert_eq!(cleared_missing.context.wait_observed_at, None);
    assert_eq!(cleared_missing.context.wait_released_at, None);

    // Positive control: a fresh wait observed once the workspace is probed again
    // IS stamped when it ends on the next probed pass.
    let mut fresh_obs = kiro_observation("unprobed-existing", t3, stall, AgentStatus::Waiting);
    fresh_obs.workspace = PathBuf::from("/repo/sub/../main");
    rig.pass(vec![with_sidecar.clone()], vec![fresh_obs], t3);
    rig.pass(vec![with_sidecar], Vec::new(), t4);
    let released =
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "unprobed-existing").unwrap();
    assert_eq!(released.context.wait_observed_at, None);
    assert_eq!(released.context.wait_released_at, Some(t4));
}

#[test]
fn ended_wait_release_posts_store_delta_only_when_sidecar_changes() {
    let stall = default_stall_secs();
    let t0 = fixed_epoch();
    let t1 = t0 + Duration::from_secs(5);
    let t2 = t1 + Duration::from_secs(5);
    let t3 = t2 + Duration::from_secs(5);
    let t4 = t3 + Duration::from_secs(5);
    let t5 = t4 + Duration::from_secs(5);
    let pane = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let durable = kiro_durable_root(&pane, "kiro-wake", t0, stall);
    let mut rig = ProducerWaitRig::new(vec![pane]);

    rig.runtime.ensure_dirs().unwrap();
    let sock_path = rig.runtime.sock_dir.join("host.1.wake.sock");
    let listener = UnixDatagram::bind(&sock_path).unwrap();
    listener.set_nonblocking(true).unwrap();

    let drain = |sock: &UnixDatagram| -> Vec<SidebarEventEnvelope> {
        let mut events = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match sock.recv(&mut buf) {
                Ok(n) => events.push(serde_json::from_slice(&buf[..n]).unwrap()),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) => panic!("unexpected wake recv error: {err}"),
            }
        }
        events
    };

    // Pass 1: open wait for live row writes `wait_observed_at` -> one StoreDelta wake.
    let first_obs = kiro_observation("kiro-wake", t0, stall, AgentStatus::Waiting);
    rig.pass(vec![durable.clone()], vec![first_obs.clone()], t0);
    let open_wakes = drain(&listener);
    assert_eq!(
        open_wakes.len(),
        1,
        "first open wait write must post one wake"
    );
    assert_eq!(
        open_wakes[0].event,
        SidebarEvent::StoreDelta {
            event_method: None,
            agent_signal: None,
        }
    );

    // Repeated open wait with unchanged observation timestamp writes nothing -> no wake.
    rig.pass(vec![durable.clone()], vec![first_obs], t0);
    assert!(
        drain(&listener).is_empty(),
        "unchanged open wait must post no wake"
    );

    // Pass 2: ended wait writes sidecar -> one StoreDelta wake.
    rig.pass(vec![durable.clone()], Vec::new(), t1);
    let wakes = drain(&listener);
    assert_eq!(wakes.len(), 1, "ended wait release must post one wake");
    assert_eq!(
        wakes[0].event,
        SidebarEvent::StoreDelta {
            event_method: None,
            agent_signal: None,
        }
    );

    // Pass 3: no ended wait -> no wake.
    rig.pass(vec![durable.clone()], Vec::new(), t2);
    assert!(
        drain(&listener).is_empty(),
        "pass with no ended wait must post no wake"
    );

    // Rule 3 when wait_released_at already postdates the release pass:
    // - a pass at or before wait_released_at skips writing wait_observed_at (Rule 1 exception);
    // - with wait_observed_at set by a pass after wait_released_at, an earlier-clocked release pass
    //   still clears it (preserving newer release) and posts one wake;
    // - when wait_observed_at is already cleared too, writes nothing and posts no wake.
    let newer = t4 + Duration::from_secs(60);
    let after_newer = newer + Duration::from_secs(5);
    assert!(
        crate::store::agent_context::record_wait_release(&rig.runtime, "kiro", "kiro-wake", newer)
            .unwrap()
    );
    rig.pass(
        vec![durable.clone()],
        vec![kiro_observation(
            "kiro-wake",
            t3,
            stall,
            AgentStatus::Waiting,
        )],
        t3,
    );
    assert!(
        drain(&listener).is_empty(),
        "pass at or before stored wait_released_at skips wait_observed_at write and posts no wake"
    );
    rig.pass(
        vec![durable.clone()],
        vec![kiro_observation(
            "kiro-wake",
            t3,
            stall,
            AgentStatus::Waiting,
        )],
        after_newer,
    );
    assert_eq!(
        drain(&listener).len(),
        1,
        "recording wait_observed_at after wait_released_at posts one wake"
    );
    rig.pass(vec![durable.clone()], Vec::new(), t4);
    assert_eq!(
        drain(&listener).len(),
        1,
        "clearing wait_observed_at under an already-newer wait_released_at still writes and wakes"
    );
    let after_clear =
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "kiro-wake").unwrap();
    assert_eq!(after_clear.context.wait_observed_at, None);
    assert_eq!(after_clear.context.wait_released_at, Some(newer));

    // Monotonic no-op (rowless session already has newer wait_released_at and no wait_observed_at).
    rig.pass(
        Vec::new(),
        vec![kiro_observation(
            "kiro-wake",
            t3,
            stall,
            AgentStatus::Waiting,
        )],
        t3,
    );
    assert!(drain(&listener).is_empty());
    rig.pass(Vec::new(), Vec::new(), t4);
    assert!(
        drain(&listener).is_empty(),
        "monotonic no-op that writes no sidecar must post no wake"
    );

    // Failed sidecar write -> no wake.
    let t5_after_newer = after_newer + Duration::from_secs(5);
    let t6_after_newer = t5_after_newer + Duration::from_secs(5);
    rig.pass(
        vec![durable.clone()],
        vec![kiro_observation(
            "kiro-wake",
            t5,
            stall,
            AgentStatus::Waiting,
        )],
        t5_after_newer,
    );
    assert_eq!(drain(&listener).len(), 1);
    std::fs::remove_dir_all(&rig.runtime.agent_context_dir).unwrap();
    std::fs::write(&rig.runtime.agent_context_dir, b"not a directory").unwrap();
    rig.pass(vec![durable], Vec::new(), t6_after_newer);
    assert!(
        drain(&listener).is_empty(),
        "failed sidecar write must post no wake"
    );
}

#[test]
fn open_wait_skips_write_while_release_postdates_pass_then_records_on_later_pass() {
    let stall = default_stall_secs();
    let t0 = fixed_epoch();
    let t1 = t0 + Duration::from_secs(5);
    let t2 = t1 + Duration::from_secs(5);
    let pane = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let durable = kiro_durable_root(&pane, "kiro-raced-release", t0, stall);
    let mut rig = ProducerWaitRig::new(vec![pane]);

    // A release stamped at `t1` (for example a settle-driven clear that landed
    // after `t0` sampled its pre-probe clock) holds `wait_released_at = Some(t1)`.
    assert!(
        crate::store::agent_context::record_wait_release(
            &rig.runtime,
            "kiro",
            "kiro-raced-release",
            t1,
        )
        .unwrap()
    );
    let sidecar_path =
        crate::store::agent_context::path_for(&rig.runtime, "kiro", "kiro-raced-release");
    let before_bytes = std::fs::read(&sidecar_path).unwrap();
    let before_stamp = FileStamp::from_metadata(&std::fs::metadata(&sidecar_path).unwrap());

    let wait_obs = kiro_observation("kiro-raced-release", t0, stall, AgentStatus::Waiting);
    let wait_at = wait_obs.last_activity;

    // Passes at `t0 < t1` and `t1 == t1` leave `wait_observed_at` unset without
    // touching the sidecar bytes or stamp.
    for pass_at in [t0, t1] {
        rig.pass(vec![durable.clone()], vec![wait_obs.clone()], pass_at);
        let record =
            crate::store::agent_context::read_one(&rig.runtime, "kiro", "kiro-raced-release")
                .unwrap();
        assert_eq!(record.context.wait_observed_at, None);
        assert_eq!(record.context.wait_released_at, Some(t1));
        assert_eq!(std::fs::read(&sidecar_path).unwrap(), before_bytes);
        assert_eq!(
            FileStamp::from_metadata(&std::fs::metadata(&sidecar_path).unwrap()),
            before_stamp
        );
    }

    // The next pass at `t2 > t1` (whose probe read strictly follows the release)
    // records `wait_observed_at` even though `wait_at < t1`.
    rig.pass(vec![durable], vec![wait_obs], t2);
    let after =
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "kiro-raced-release").unwrap();
    assert_eq!(after.context.wait_observed_at, Some(wait_at));
    assert_eq!(after.context.wait_released_at, Some(t1));
}

#[test]
fn producer_wait_reconciliation_rules_cover_updates_fresh_clear_and_non_running_guards() {
    let stall = default_stall_secs();
    let t0 = fixed_epoch();
    let t1 = t0 + Duration::from_secs(5);
    let t2 = t1 + Duration::from_secs(5);
    let main_pane = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let other_pane = test_support::pane("2", Some("kiro-cli"), Some("/repo/other"));

    let running_main = kiro_durable_root(&main_pane, "running-main", t0, stall);
    let mut idle_main = kiro_durable_root(&main_pane, "idle-main", t0, stall);
    idle_main.status = AgentStatus::Idle;
    let mut ended_main = kiro_durable_root(&main_pane, "ended-main", t0, stall);
    ended_main.ended_at = Some(t0);
    ended_main.registered_at = Some(t0);
    let mut running_other = kiro_durable_root(&other_pane, "running-other", t0, stall);
    running_other.worktree_path = Some("/repo/other".to_owned());

    let mut rig = ProducerWaitRig::new(vec![main_pane.clone()]);

    // Rule 1: follows a moved observation `last_activity` on a live row, skips an
    // ended row, and writes nothing on a repeated pass with the same timestamp.
    let obs_v1 = kiro_observation("running-main", t0, stall, AgentStatus::Waiting);
    let wait_v1 = obs_v1.last_activity;
    let mut obs_v2 = obs_v1.clone();
    obs_v2.last_activity = wait_v1 + Duration::from_secs(12);
    let wait_v2 = obs_v2.last_activity;
    let obs_ended = kiro_observation("ended-main", t0, stall, AgentStatus::Waiting);

    rig.pass(
        vec![running_main.clone(), ended_main.clone()],
        vec![obs_v1, obs_ended],
        t0,
    );
    assert_eq!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "running-main")
            .and_then(|record| record.context.wait_observed_at),
        Some(wait_v1)
    );
    assert!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "ended-main").is_none(),
        "ended row must not gain wait_observed_at"
    );

    rig.pass(vec![running_main.clone()], vec![obs_v2], t1);
    let updated =
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "running-main").unwrap();
    assert_eq!(updated.context.wait_observed_at, Some(wait_v2));

    // Seed stored `wait_observed_at` on `idle-main` and `running-other` to prove
    // Rule 4 on a fresh producer (empty watched-wait memory, e.g. after host restart)
    // clears only live Running rows in probed workspaces without touching wait_released_at.
    assert!(
        crate::store::agent_context::record_wait_observed(
            &rig.runtime,
            "kiro",
            "idle-main",
            Some(wait_v2),
            t1,
        )
        .unwrap()
    );
    assert!(
        crate::store::agent_context::record_wait_observed(
            &rig.runtime,
            "kiro",
            "running-other",
            Some(wait_v2),
            t1,
        )
        .unwrap()
    );
    rig.projection_state = AgentProjectionState::default();

    let after_restart = rig.pass(
        vec![
            running_main.clone(),
            idle_main.clone(),
            ended_main,
            running_other.clone(),
        ],
        Vec::new(),
        t2,
    );
    let cleared =
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "running-main").unwrap();
    assert_eq!(
        (
            cleared.context.wait_observed_at,
            cleared.context.wait_released_at,
            row_by_id(&after_restart, "running-main").status(),
        ),
        (None, None, Some(AgentStatus::Failed)),
        "Rule 4 clears stale wait_observed_at on a fresh producer without stamping release"
    );
    assert_eq!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "idle-main")
            .and_then(|record| record.context.wait_observed_at),
        Some(wait_v2),
        "Rule 4 leaves non-Running rows alone"
    );
    assert_eq!(
        crate::store::agent_context::read_one(&rig.runtime, "kiro", "running-other")
            .and_then(|record| record.context.wait_observed_at),
        Some(wait_v2),
        "Rule 4 leaves rows outside probed workspaces alone"
    );
}

#[test]
fn failed_observed_wait_sidecar_write_logs_debug_without_failing_pass() {
    let stall = default_stall_secs();
    let t0 = fixed_epoch();
    let pane = test_support::pane("1", Some("kiro-cli"), Some("/repo/main"));
    let durable = kiro_durable_root(&pane, "kiro-open-err", t0, stall);
    let mut rig = ProducerWaitRig::new(vec![pane]);

    std::fs::remove_dir_all(&rig.runtime.agent_context_dir).unwrap();
    std::fs::write(&rig.runtime.agent_context_dir, b"not a directory").unwrap();

    let logs = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(Arc::new(logs.reopen().unwrap()))
        .finish();
    let folded = tracing::subscriber::with_default(subscriber, || {
        rig.pass(
            vec![durable],
            vec![kiro_observation(
                "kiro-open-err",
                t0,
                stall,
                AgentStatus::Waiting,
            )],
            t0,
        )
    });
    assert!(folded.rows().any(|row| row.id == "kiro-open-err"));
    let log_text = std::fs::read_to_string(logs.path()).unwrap();
    assert!(
        log_text.contains("DEBUG")
            && log_text.contains("session.wait_observed")
            && !log_text.contains("WARN"),
        "level-triggered observed-wait write failure should log at debug, not warn:\n{log_text}"
    );
}

#[test]
fn paneless_recorded_antigravity_wait_reconciles_from_pane_discovery() {
    let agy_home = tempfile::tempdir().unwrap();
    let owner_id = "11111111-1111-4111-8111-111111111111";
    let paneless_id = "22222222-2222-4222-8222-222222222222";
    let stall = default_stall_secs();
    let t0 = fixed_epoch();
    let t1 = t0 + Duration::from_secs(5);
    let t2 = t1 + Duration::from_secs(5);
    let last_hook = t0 - Duration::from_secs(stall + 120);
    let wait_at = t0 - Duration::from_secs(10);
    let moved_on_at = t2 - Duration::from_secs(1);

    let write_agy_transcript = |id: &str, body: &str| {
        let path = agy_home
            .path()
            .join("brain")
            .join(id)
            .join(".system_generated/logs/transcript_full.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        path
    };
    let owner_path = write_agy_transcript(
        owner_id,
        &format!(
            "{{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{last_hook}\",\"content\":\"keep running\"}}\n"
        ),
    );
    let paneless_waiting = format!(
        concat!(
            "{{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{last_hook}\",\"content\":\"deploy?\"}}\n",
            "{{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{wait_at}\",\"content\":\"asking\",\"tool_calls\":[{{\"name\":\"ask_question\",\"args\":{{\"questions\":[{{\"question\":\"Proceed with deploy?\"}}]}}}}]}}\n"
        ),
        last_hook = last_hook,
        wait_at = wait_at,
    );
    let paneless_path = write_agy_transcript(paneless_id, &paneless_waiting);

    let pane = test_support::pane("1", Some("agy"), Some("/repo/main"));
    let mut owner_row = agent("antigravity", owner_id, last_hook);
    owner_row.pane = Some(pane.clone());
    owner_row.worktree_path = Some("/repo/main".to_owned());
    owner_row.transcript_path = Some(owner_path.to_string_lossy().into_owned());

    let mut paneless_row = agent("antigravity", paneless_id, last_hook);
    paneless_row.pane = None;
    paneless_row.worktree_path = Some("/repo/main".to_owned());
    paneless_row.turn_started_at = Some(last_hook);
    paneless_row.last_activity = last_hook;
    paneless_row.last_seen = last_hook;
    paneless_row.transcript_path = Some(paneless_path.to_string_lossy().into_owned());

    let login_env = std::collections::BTreeMap::from([(
        "RIMZ_ANTIGRAVITY_HOME".to_owned(),
        agy_home.path().display().to_string(),
    )]);
    let adapter = crate::agents::find_definition("antigravity").expect("antigravity adapter");
    let kind = crate::ids::AgentKind::new_unchecked("antigravity");
    let mut rig = ProducerWaitRig::new(vec![pane.clone()]);

    let discover = |rig: &ProducerWaitRig, agents: &[AgentState], now: Timestamp| {
        let snapshot =
            SidebarSnapshot::build_with_agents(rig.workspace.clone(), agents.to_vec(), now);
        let inputs = LocalSessionInputs::from_panes(&rig.panes);
        let demands = inputs.pane_demands(&snapshot, &rig.panes);
        let agy_demands = demands
            .get(&kind)
            .expect("antigravity must declare PerPane demands");
        assert!(
            agy_demands[0]
                .recorded
                .iter()
                .any(|recorded| recorded.id == paneless_id),
            "recorded demand must include the paneless row"
        );
        adapter
            .discover_pane_sessions(agy_demands, &login_env, now)
            .expect("antigravity must implement discover_pane_sessions")
    };

    let agents = vec![owner_row, paneless_row];
    let pass1_obs = discover(&rig, &agents, t0);
    rig.pass(agents.clone(), pass1_obs, t0);
    let sidecar_path =
        crate::store::agent_context::path_for(&rig.runtime, "antigravity", paneless_id);
    let after_pass1 =
        crate::store::agent_context::read_one(&rig.runtime, "antigravity", paneless_id)
            .expect("pass 1 must stamp wait_observed_at on the paneless row");
    assert_eq!(after_pass1.context.wait_observed_at, Some(wait_at));
    assert_eq!(after_pass1.context.wait_released_at, None);
    let bytes_after_pass1 = std::fs::read(&sidecar_path).unwrap();
    let stamp_after_pass1 = FileStamp::from_metadata(&std::fs::metadata(&sidecar_path).unwrap());

    let pass2_obs = discover(&rig, &agents, t1);
    rig.pass(agents.clone(), pass2_obs, t1);
    let after_pass2 =
        crate::store::agent_context::read_one(&rig.runtime, "antigravity", paneless_id)
            .expect("pass 2 must keep wait_observed_at");
    assert_eq!(after_pass2.context.wait_observed_at, Some(wait_at));
    assert_eq!(after_pass2.context.wait_released_at, None);
    assert_eq!(std::fs::read(&sidecar_path).unwrap(), bytes_after_pass1);
    assert_eq!(
        FileStamp::from_metadata(&std::fs::metadata(&sidecar_path).unwrap()),
        stamp_after_pass1
    );

    let paneless_answered = format!(
        concat!(
            "{waiting}",
            "{{\"step_index\":2,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{moved_on_at}\",\"content\":\"yes\"}}\n",
            "{{\"step_index\":3,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{moved_on_at}\",\"content\":\"deployed\"}}\n"
        ),
        waiting = paneless_waiting,
        moved_on_at = moved_on_at,
    );
    write_agy_transcript(paneless_id, &paneless_answered);

    let pass3_obs = discover(&rig, &agents, t2);
    rig.pass(agents, pass3_obs, t2);
    let after_pass3 =
        crate::store::agent_context::read_one(&rig.runtime, "antigravity", paneless_id)
            .expect("pass 3 must keep sidecar with release stamp");
    assert_eq!(after_pass3.context.wait_observed_at, None);
    assert_eq!(after_pass3.context.wait_released_at, Some(t2));
}

#[test]
fn oneshot_sidebar_enrich_binds_antigravity_pane_own_conversation_via_pane_demand() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_root = dir.path().join("repo");
    std::fs::create_dir_all(&workspace_root).unwrap();
    let workspace_str = workspace_root.to_string_lossy().into_owned();
    let workspace = WorkspaceId::from_project_root(&workspace_root);
    let state = StatePaths::under(workspace.clone(), &dir.path().join("state")).unwrap();
    let runtime = RuntimePaths::under(workspace.clone(), &dir.path().join("runtime")).unwrap();
    state.ensure_dirs().unwrap();
    runtime.ensure_dirs().unwrap();

    let agy_home = dir.path().join("antigravity");
    let conv_id = "11111111-1111-4111-8111-111111111111";
    let t0 = fixed_epoch();
    let t1 = t0 + Duration::from_secs(2);
    let transcript_path = agy_home
        .join("brain")
        .join(conv_id)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(transcript_path.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript_path,
        format!(
            concat!(
                "{{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{t0}\",\"content\":\"bound via pane demand\"}}\n",
                "{{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{t1}\",\"content\":\"done\"}}\n"
            ),
            t0 = t0,
            t1 = t1,
        ),
    )
    .unwrap();

    let mut config = crate::config::MachineConfig::default();
    let login: crate::ids::LoginName = "oneshot".parse().unwrap();
    config.accounts.antigravity.insert(
        login.clone(),
        crate::config::NamedAccount {
            home: Some(agy_home),
            history: crate::config::AccountHistory::Standalone,
            ..Default::default()
        },
    );
    config
        .accounts
        .use_accounts
        .insert(crate::ids::AgentKind::new_unchecked("antigravity"), login);

    let pane = test_support::pane("1", Some("agy"), Some(&workspace_str));
    let mut row = agent("antigravity", conv_id, t0);
    row.pane = Some(pane.clone());
    row.worktree_path = Some(workspace_str);
    row.transcript_path = None;
    row.prompt = None;

    let frame = assemble_frame(vec![pane], 123, "rimz-oneshot".to_owned());
    let refreshed = enrich_with_refresh(
        SidebarSnapshot::build_with_agents(workspace, vec![row], t1),
        Some(frame),
        &state,
        &runtime,
        &InspectOptions {
            target: None,
            exclude: None,
            min_pane_cache_ms: None,
        },
        Arc::new(config),
        |_, _, _| crate::sidebar::refresh::RefreshedLanes {
            spending: Default::default(),
            accounts: Default::default(),
            pr_states: Default::default(),
            branch_ci: Default::default(),
        },
    );

    let bound = refreshed
        .agents
        .iter()
        .find(|agent| agent.agent_id == conv_id)
        .expect("antigravity row present");
    assert_eq!(
        bound.transcript_path.as_deref(),
        Some(transcript_path.to_string_lossy().as_ref()),
        "one-shot sidebar enrich must bind the pane's own conversation through pane demand"
    );
    assert_eq!(bound.prompt.as_deref(), Some("bound via pane demand"));
}

#[test]
fn fast_fold_builds_pane_index_and_pane_refs_once_per_group() {
    use crate::sidebar::refresh::daemon_reap::{CodexDaemonReap, codex_daemon_reap_path};
    use crate::testkit::host_pass::{Counter, thread_counters};

    let pane = crate::sidebar::test_support::pane("terminal_1", "claude", "/repo/main");
    let rig = ProducerWaitRig::new(vec![pane]);
    let mut cursor = RollupCursor::new();
    let counts = thread_counters();

    counts.reset();
    let _ = HostInputs::fold(Some(&rig.retained), &mut cursor, &rig.state, &rig.runtime).unwrap();
    assert_eq!(
        (
            counts.get(Counter::PaneBindingIndexBuild),
            counts.get(Counter::PaneFrameToRefs),
            counts.get(Counter::ApplyMachineConfig),
        ),
        (1, 1, 1),
        "fast fold without observations or daemon reap: 1 pane-fold index, 1 enrich to_pane_refs, 1 apply_machine_config"
    );

    crate::disk::atomic::write_temp_then_rename_cache(
        &codex_daemon_reap_path(&rig.runtime),
        &CodexDaemonReap {
            produced_at_ms: crate::utils::time::unix_now_ms(),
            daemon_pids: std::collections::BTreeSet::from([77]),
            loaded: Some(std::collections::BTreeSet::new()),
        },
    )
    .unwrap();
    counts.reset();
    let _ = HostInputs::fold(Some(&rig.retained), &mut cursor, &rig.state, &rig.runtime).unwrap();
    assert_eq!(
        (
            counts.get(Counter::PaneBindingIndexBuild),
            counts.get(Counter::PaneFrameToRefs),
            counts.get(Counter::ApplyMachineConfig),
        ),
        (2, 1, 1),
        "fast fold without observations and with daemon reap: 1 reap + 1 pane-fold index, 1 enrich to_pane_refs, 1 apply_machine_config"
    );
}
