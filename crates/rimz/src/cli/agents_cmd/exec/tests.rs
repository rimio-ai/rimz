use super::*;
use clap::Parser;
use rimz::agents::{LaunchParams, PermissionMode};
use rimz::harness::launch::{ExecAction, ExecIdentity, ExecRequest, ProviderAccountState};
use rimz::harness::run_wake::ExpectedRunFrame;
use rimz::ids::{AgentKind, AgentSessionId, MuxName, WorkspaceId};
use rimz::store::run::{RunRecord, RunStatus};
use std::path::{Path, PathBuf};

fn design_lane() -> rimz::ids::Lane {
    serde_json::from_value(serde_json::json!({"home": "trunk", "path": "/repo", "name": "design"}))
        .expect("lane decodes")
}

#[test]
fn a_restart_abandons_its_run_when_the_session_or_the_turn_does_not_go_on() {
    let order = |abandons: Option<&str>| rimz::agents::state::RestartOrder {
        ordered_at: jiff::Timestamp::UNIX_EPOCH,
        tried: true,
        account: None,
        continue_session: false,
        no_continue: false,
        run: None,
        abandons_run: abandons.map(str::to_owned),
        unbriefed: false,
    };
    assert_eq!(abandoned_run(&order(None), None), None);
    assert_eq!(
        abandoned_run(&order(Some("stopped")), None).as_deref(),
        Some("stopped")
    );
    assert_eq!(
        abandoned_run(&order(Some("stopped")), Some("no recorded conversation")).as_deref(),
        Some("restarted fresh (no recorded conversation); its session did not resume")
    );
}

const SAMPLE_EXEC_REQUEST_UNLOAD_WAKE_18C9787075: &str = r#"{"kind":"claude","action":{"action":"resume","session_id":"sess-1","extra_args":[]},"system_prompt_file":null,"provider_account":{"state":"unbound"},"run_id":null,"worktree_path":"/tmp/wt","close_pane_on_exit":true,"exit_on_run_completion":false,"subagent":false,"no_continue":true,"unload_wake":{"frozen_at":"2026-12-20T09:00:00Z","unloaded_at":"2026-12-20T09:05:00Z","reclaimed_bytes":2048,"entered_worktree":"/tmp/wt","close_pane_on_exit":true},"identity":{"name":"otter","name_explicit":false,"launch_id":"launch_1","params":{}}}"#;

#[cfg(unix)]
pub(super) fn restart_order(second: i64, tried: bool) -> rimz::agents::state::RestartOrder {
    rimz::agents::state::RestartOrder {
        ordered_at: jiff::Timestamp::from_second(second).unwrap(),
        tried,
        account: None,
        continue_session: true,
        no_continue: false,
        run: None,
        abandons_run: None,
        unbriefed: false,
    }
}

#[cfg(unix)]
#[test]
fn a_wake_from_an_older_hold_goes_back_for_the_order_on_its_panes_marker() {
    let mut request = rimz::harness::launch::decode_exec_envelope(
        "claude",
        Some(Path::new("/tmp/wt")),
        SAMPLE_EXEC_REQUEST_UNLOAD_WAKE_18C9787075,
    )
    .unwrap()
    .request()
    .clone();
    assert!(carries_an_older_order(
        &request,
        Some(&restart_order(1, false))
    ));
    assert!(!carries_an_older_order(
        &request,
        Some(&restart_order(1, true))
    ));
    assert!(!carries_an_older_order(&request, None));
    request.hibernate_wake.as_mut().unwrap().restart = Some(restart_order(1, true));
    assert!(
        !carries_an_older_order(&request, Some(&restart_order(1, false))),
        "the wake already carries the marker's order"
    );
    assert!(carries_an_older_order(
        &request,
        Some(&restart_order(2, false))
    ));
    request.hibernate_wake = None;
    assert!(!carries_an_older_order(
        &request,
        Some(&restart_order(1, false))
    ));
}

#[cfg(unix)]
#[test]
fn a_wake_marks_its_order_tried_whether_the_marker_or_the_request_holds_it() {
    assert_eq!(
        ordered_wake(Some(restart_order(2, false)), Some(restart_order(1, false))),
        Some(restart_order(2, true))
    );
    assert_eq!(
        ordered_wake(None, Some(restart_order(1, false))),
        Some(restart_order(1, true))
    );
    assert_eq!(ordered_wake(None, None), None);
}

#[cfg(unix)]
struct RestingRoom {
    _dir: tempfile::TempDir,
    workspace: rimz::ResolvedWorkspace,
    store: rimz::Store,
    source: rimz::agents::AgentState,
}

#[cfg(unix)]
impl RestingRoom {
    fn new() -> Self {
        use rimz::store::writer::{AgentLaunchName, AgentLaunchScope};
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let workspace = test_workspace(&root);
        let paths = rimz::StatePaths::for_project_root(&root).unwrap();
        let runtime = rimz::RuntimePaths::for_state(&paths).unwrap();
        let store = rimz::Store::open(paths, runtime).unwrap();
        store.record_workspace(&workspace).unwrap();
        let launched = store
            .begin_agent_launch_batch(
                &[claude_launch(
                    "launch_a",
                    AgentLaunchName::Explicit("otter".into()),
                )],
                AgentLaunchScope {
                    session_name: "room".into(),
                    cwd: root.clone(),
                    branch: None,
                    description: None,
                },
            )
            .unwrap();
        store
            .bind_agent_launch(
                launched.single_identity().unwrap(),
                "room",
                &root,
                &rimz::ids::PaneId::parse("tmux:%1").unwrap(),
                None,
            )
            .unwrap();
        let source = store.audit_rows().unwrap().iter().next().unwrap().clone();
        Self {
            _dir: dir,
            workspace,
            store,
            source,
        }
    }

    fn hold(&self, epoch: Option<u32>) -> rimz::harness::launch::HibernateHoldRequest {
        rimz::harness::launch::HibernateHoldRequest {
            workspace_id: self.workspace.workspace_id.clone(),
            session_name: "room".into(),
            project_root: self.workspace.project_root.clone(),
            kind: self.source.kind.clone(),
            agent_id: self.source.agent_id.clone(),
            launch_id: Some(self.source.launch_key().clone()),
            name: None,
            handle: None,
            epoch,
            cwd: None,
            entered_worktree: None,
            close_pane_on_exit: false,
            attach_on_start: true,
            wake_error: None,
            wake_retry: None,
            restart: None,
            since: None,
            reclaimed_bytes: 0,
        }
    }
}

#[cfg(unix)]
fn claude_launch(
    id: &str,
    name: rimz::store::writer::AgentLaunchName,
) -> rimz::store::writer::AgentLaunchRequest {
    rimz::store::writer::AgentLaunchRequest {
        kind: AgentKind::new_unchecked("claude"),
        agent_id: id.into(),
        name,
        launch: LaunchParams::default(),
        run_id: None,
        prompt: None,
        login: rimz::store::writer::LaunchLogin::RoomDefault,
    }
}

#[cfg(unix)]
#[test]
fn a_replacement_that_comes_too_late_neither_attaches_nor_takes_the_run() {
    let room = RestingRoom::new();
    let scope = rimz::store::writer::AgentLaunchScope {
        session_name: "room".into(),
        cwd: room.workspace.project_root.clone(),
        branch: None,
        description: None,
    };
    let reserved = room
        .store
        .begin_agent_swap(
            &room.source,
            &claude_launch("launch_b", rimz::store::writer::AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap();
    let identity = reserved.single_identity().unwrap();
    room.store.abort_agent_swap(identity, &scope).unwrap();
    let paths = room.store.paths();
    let run = RunRecord::new(
        paths.workspace_id.clone(),
        room.source.kind.clone(),
        PermissionMode::Auto,
        "work".into(),
        room.workspace.project_root.clone(),
    );
    rimz::harness::run::create(paths, &run).unwrap();
    let sleeping = record_hibernating_entry(
        paths,
        room.store.runtime_paths(),
        &rimz::ids::PaneId::parse("tmux:%1").unwrap(),
        &mut room.hold(None),
    );
    assert_eq!(sleeping, None);
    let asleep = rimz::store::hibernate::read(paths);
    assert_eq!(asleep.len(), 1);
    let mut hold = room.hold(identity.launch.epoch);
    hold.restart = Some(rimz::agents::state::RestartOrder {
        run: Some(run.run_id.clone()),
        ..restart_order(1, false)
    });
    let refused = attach_and_record_hibernating(
        paths,
        room.store.runtime_paths(),
        &rimz::ids::PaneId::parse("tmux:%2").unwrap(),
        &mut hold,
    );
    let kept = rimz::harness::run::load(paths, &run.run_id).unwrap();
    assert_eq!(kept.handed_over_from, None);
    let refused = format!("{:#}", refused.unwrap_err());
    assert!(
        refused.contains("was cancelled or failed before its replacement bound"),
        "{refused}"
    );
    assert_eq!(
        rimz::store::hibernate::read(paths),
        asleep,
        "the agent asleep in the old pane is left to sleep"
    );
    let pane = rimz::ids::PaneId::parse("tmux:%2").unwrap();
    let (_, order) = rimz::harness::hibernate::requested_wake(room.store.runtime_paths(), &pane);
    assert_eq!(order, None);
    let rows = room.store.audit_rows().unwrap();
    let agent = rows
        .iter()
        .find(|row| row.agent_id == room.source.agent_id)
        .unwrap();
    assert_eq!(agent, &room.source, "the agent still runs in its old pane");
}

#[cfg(unix)]
#[test]
fn a_replacement_keeps_its_restart_when_the_replaced_hold_rests_after_it() {
    let room = RestingRoom::new();
    let (paths, runtime) = (room.store.paths(), room.store.runtime_paths());
    let pane = rimz::ids::PaneId::parse("tmux:%2").unwrap();
    let mut hold = room.hold(None);
    hold.restart = Some(restart_order(1, false));
    attach_and_record_hibernating(paths, runtime, &pane, &mut hold).unwrap();

    let mut replaced = room.hold(None);
    let old_pane = rimz::ids::PaneId::parse("tmux:%1").unwrap();
    record_hibernating_entry(paths, runtime, &old_pane, &mut replaced);

    let (_, order) = rimz::harness::hibernate::requested_wake(runtime, &pane);
    assert_eq!(order, Some(restart_order(1, false)));
}

#[cfg(unix)]
#[test]
fn a_replacement_that_attached_keeps_the_replaced_hold_from_waking() {
    let room = RestingRoom::new();
    let (paths, runtime) = (room.store.paths(), room.store.runtime_paths());
    let old = rimz::ids::PaneId::parse("tmux:%1").unwrap();
    record_hibernating_entry(paths, runtime, &old, &mut room.hold(None));
    let mut hold = room.hold(None);
    hold.restart = Some(restart_order(1, false));
    let new = rimz::ids::PaneId::parse("tmux:%2").unwrap();
    attach_and_record_hibernating(paths, runtime, &new, &mut hold).unwrap();
    assert_eq!(rimz::store::hibernate::read(paths), []);
    assert!(rimz::harness::hibernate::is_pane_marked_closing(
        paths, &old
    ));
}

#[cfg(unix)]
#[test]
fn a_replaced_pane_never_settles_the_run_its_replacement_carries_on() {
    let room = RestingRoom::new();
    let (paths, runtime) = (room.store.paths(), room.store.runtime_paths());
    let old = rimz::ids::PaneId::parse("tmux:%1").unwrap();
    let new = rimz::ids::PaneId::parse("tmux:%2").unwrap();
    let mut record = RunRecord::new(
        paths.workspace_id.clone(),
        room.source.kind.clone(),
        PermissionMode::Auto,
        "work".into(),
        room.workspace.project_root.clone(),
    );
    record.status = RunStatus::Running;
    record.pane_id = Some(old.clone());
    record.handed_over_from = Some(old.clone());
    rimz::harness::run::create(paths, &record).unwrap();
    let context = RunExecContext {
        run_id: record.run_id.clone(),
        store: room.store.clone(),
        session_name: "room".to_owned(),
        workspace: room.workspace.clone(),
    };
    let globals = GlobalFlags {
        mux: None,
        zellij: false,
        tmux: false,
        root: Some(room.workspace.project_root.clone()),
        color: crate::cli::ColorWhen::Never,
    };
    let old_wrapper_exits = |when: &str| {
        settle_exited_run(&context, &globals, Duration::ZERO, Some(&old), None, || {
            panic!("{when}: the replaced wrapper reported the run")
        });
        let run = rimz::harness::run::load(paths, &record.run_id).unwrap();
        assert_eq!(run.status, RunStatus::Running, "{when}");
        run
    };
    let mut hold = room.hold(None);
    let order = |tried| rimz::agents::state::RestartOrder {
        run: Some(record.run_id.clone()),
        ..restart_order(1, tried)
    };
    hold.restart = Some(order(false));
    attach_and_record_hibernating(paths, runtime, &new, &mut hold).unwrap();
    old_wrapper_exits("after the replacement attached");
    rimz::harness::run::record_pane(paths, &record.run_id, new.clone()).unwrap();
    let bound = old_wrapper_exits("after the replacement bound");
    assert!(!bound.superseded_in(&new), "the replacement owns the run");
    hold.restart = Some(order(true));
    attach_and_record_hibernating(paths, runtime, &new, &mut hold).unwrap();
    let refused = old_wrapper_exits("after the replacement was refused");
    assert!(
        refused.superseded_in(&new),
        "a late end of the refused provider leaves the run to the sleeping agent"
    );
}

#[cfg(unix)]
#[test]
fn a_fresh_wake_that_cannot_be_written_releases_its_reservation() {
    let room = RestingRoom::new();
    let runtime = rimz::RuntimePaths::under(
        room.workspace.workspace_id.clone(),
        &room.workspace.project_root,
    )
    .unwrap();
    let prompts = runtime.prompt_dir();
    let _ = std::fs::remove_dir_all(&prompts);
    std::fs::create_dir_all(prompts.parent().unwrap()).unwrap();
    std::fs::write(&prompts, "").unwrap();
    let mut control = supervisor::ControlSocket::bind(
        room.store.runtime_paths(),
        &rimz::ids::PaneId::parse("tmux:%1").unwrap(),
    )
    .unwrap();
    let globals = GlobalFlags {
        mux: None,
        zellij: false,
        tmux: false,
        root: Some(room.workspace.project_root.clone()),
        color: crate::cli::ColorWhen::Never,
    };
    let Err(error) = exec_woken_agent(&room.hold(None), &runtime, &mut control, false, &globals);
    assert!(
        format!("{error:#}").contains("encoding resumed exec request"),
        "{error:#}"
    );
    let rows = room.store.audit_rows().unwrap();
    let reserved = rows.iter().find(|row| row.epoch == 1).unwrap();
    assert!(reserved.session_over(), "{:?}", reserved.ended_at);
}

#[cfg(unix)]
#[test]
fn a_restart_whose_wake_image_cannot_start_rests_with_its_order_tried() {
    let room = RestingRoom::new();
    let (paths, runtime) = (room.store.paths(), room.store.runtime_paths());
    let pane = rimz::ids::PaneId::parse("tmux:%1").unwrap();
    for (marker, carried) in [
        (Some(restart_order(1, false)), None),
        (None, Some(restart_order(1, false))),
    ] {
        let mut hold = room.hold(None);
        hold.restart = carried;
        rimz::harness::hibernate::record_wake_pending(
            runtime,
            &pane,
            &hold.kind,
            &hold.agent_id,
            Some(std::process::id()),
            None,
            false,
            marker,
        );
        let error = anyhow::anyhow!("Permission denied");
        assert!(record_failed_wake(paths, runtime, &pane, &mut hold, &error).is_none());
        assert_eq!(hold.restart, Some(restart_order(1, true)));
        let [entry] = &rimz::store::hibernate::read(paths)[..] else {
            panic!("one entry rests in the pane");
        };
        assert_eq!(entry.restart, Some(restart_order(1, true)));
        assert_eq!(entry.wake_error.as_deref(), Some("Permission denied"));
    }
}

/// A restart that asked for a continue gets one, and so does a team leader resumed
/// while its board has no open stage, unless the stage re-wake stands in for it, the restart
/// passed `--no-continue`, or the configured text is blank; any other resume gets none.
#[test]
fn a_restarted_session_takes_one_continue_unless_a_stage_rewake_stands_in() {
    use rimz::harness::team_stage::ResumeWake;
    let stage = || {
        ResumeWake::Stage(Box::new(rimz::harness::team_stage::FlipReceipt {
            board: PathBuf::from("/repo/.rimz/team/blackboard.md"),
            from: Some("Build".to_owned()),
            to: "Build".to_owned(),
            owner: Some("coder".to_owned()),
            delivery: rimz::harness::team_stage::Delivery::SelfOwned,
            compaction: rimz::harness::team_stage::Compaction::Ineligible,
            signal_event: rimz::ids::EventId::new(),
        }))
    };
    let request = |continue_session, no_continue| {
        let mut request = minimal_exec_request(
            "claude",
            ExecAction::Resume {
                session_id: "resumed".to_owned(),
                extra_args: Vec::new(),
            },
        );
        request.continue_session = continue_session;
        request.no_continue = no_continue;
        request
    };
    let cases = [
        (request(true, false), ResumeWake::Nobody, " continue\n"),
        (request(true, false), stage(), "continue"),
        (request(true, false), ResumeWake::Nobody, "  "),
        (request(false, false), ResumeWake::Nobody, "continue"),
        (request(false, false), ResumeWake::Leader, "continue"),
        (request(true, false), ResumeWake::Leader, "continue"),
        (request(false, true), ResumeWake::Leader, "continue"),
        (request(false, false), ResumeWake::Leader, " "),
    ];
    assert_eq!(
        cases
            .iter()
            .map(|(request, wake, text)| resume_continue_text(request, wake, text))
            .collect::<Vec<_>>(),
        [
            Some("continue"),
            None,
            None,
            None,
            Some("continue"),
            Some("continue"),
            None,
            None
        ]
    );
}

/// A resumed session is bound to exactly one pane at a time, and the
/// replacement stamps that binding before it spawns its provider. The
/// exiting wrapper's argv-identity fallback therefore reads the binding to
/// tell itself apart from a replacement that already took the session
/// over: superseded, it ends nothing and retires nothing.
#[test]
fn a_session_bound_to_another_pane_supersedes_the_exiting_wrapper() {
    let kind = AgentKind::new_unchecked("claude");
    let session = AgentSessionId::from("resumed");
    let pane = |id: &str| rimz::ids::PaneId::parse(id).expect("normalized pane id");
    let bound = |id: Option<&str>| {
        let mut agent = rimz::testkit::agent_state("claude", "resumed", jiff::Timestamp::now());
        agent.pane = id.map(|id| rimz::pane::PaneRef::from_id(pane(id)));
        agent
    };
    let own = pane("tmux:%1");

    assert!(
        session_bound_to_another_pane(&[bound(Some("tmux:%2"))], &kind, &session, Some(&own)),
        "the replacement's pane supersedes this wrapper"
    );
    assert!(
        !session_bound_to_another_pane(&[bound(Some("tmux:%1"))], &kind, &session, Some(&own)),
        "the wrapper's own binding is not a supersession"
    );
    assert!(
        !session_bound_to_another_pane(&[bound(None)], &kind, &session, Some(&own)),
        "an unbound session leaves the fallback to decide"
    );
    assert!(
        !session_bound_to_another_pane(&[], &kind, &session, Some(&own)),
        "no row for the session is no evidence of a replacement"
    );
    assert!(
        session_bound_to_another_pane(&[bound(Some("tmux:%1"))], &kind, &session, None),
        "a wrapper with no pane of its own can claim no binding"
    );
    assert!(
        !session_bound_to_another_pane(
            &[bound(Some("tmux:%2"))],
            &AgentKind::new_unchecked("codex"),
            &session,
            Some(&own)
        ),
        "another provider's binding on the same session id is not this one"
    );
}

/// A woken provider's unsuccessful exit failed its resume while its resume stamp stands: for a
/// kind that reports its start on resume at any time, and for a kind that may report nothing
/// until a prompt only inside the startup window.
#[cfg(unix)]
#[test]
fn a_resume_failed_only_while_the_provider_never_reported() {
    let stamped = jiff::Timestamp::from_second(1_000).expect("timestamp");
    let resumed = |kind: &str, resumed_at: Option<jiff::Timestamp>| {
        let mut agent = rimz::testkit::agent_state(kind, "resumed", stamped);
        agent.resumed_at = resumed_at;
        agent
    };
    let early = stamped + std::time::Duration::from_secs(5);
    let late =
        stamped + rimz::harness::run::CARD_EVIDENCE_WINDOW + std::time::Duration::from_secs(1);

    assert!(
        resume_failed(None, early),
        "no row for the session never reported"
    );
    let claude = resumed("claude", Some(stamped));
    assert!(resume_failed(Some(&claude), early));
    assert!(
        resume_failed(Some(&claude), late),
        "a reporting kind's standing stamp proves it never reported"
    );
    let codex = resumed("codex", Some(stamped));
    assert!(
        resume_failed(Some(&codex), early),
        "a lazy kind that exits at startup failed its resume"
    );
    assert!(
        !resume_failed(Some(&codex), late),
        "a lazy kind may stay silent until a prompt"
    );
    for kind in ["claude", "codex"] {
        assert!(
            !resume_failed(Some(&resumed(kind, None)), early),
            "{kind}: a provider report cleared the stamp"
        );
    }
}

const OWN_PANE: &str = "tmux:%1";

fn pane_ref(id: &str) -> rimz::pane::PaneRef {
    rimz::pane::PaneRef::from_id(rimz::ids::PaneId::parse(id).expect("normalized pane id"))
}

/// A codex row stamped on `pane`, last touched `activity_secs` after the epoch.
fn pane_row(
    session: &str,
    launch: Option<&str>,
    pane: &str,
    activity_secs: i64,
    ended: bool,
) -> rimz::agents::AgentState {
    let at = jiff::Timestamp::from_second(activity_secs).expect("timestamp");
    let mut agent = rimz::testkit::agent_state("codex", session, at);
    agent.name = Some(format!("name-{session}"));
    agent.launch_id = launch.map(AgentSessionId::from);
    agent.pane = Some(pane_ref(pane));
    agent.ended_at = ended.then_some(at);
    agent
}

fn exit_request(launch: Option<&str>, resume: Option<&str>) -> ExecRequest {
    let mut request = bare_exec_args();
    request.identity.launch_id = launch.map(ToOwned::to_owned);
    if let Some(session) = resume {
        request.action = ExecAction::Resume {
            session_id: session.to_owned(),
            extra_args: Vec::new(),
        };
    }
    request
}

fn ends(agents: &[rimz::agents::AgentState], request: &ExecRequest) -> Option<String> {
    let own = rimz::ids::PaneId::parse(OWN_PANE).expect("normalized pane id");
    exit_end_target(agents, Some(&own), request).map(|ended| ended.agent_id.to_string())
}

#[test]
fn a_resumed_wrapper_wakes_a_record_queued_for_its_agent_before_a_cross_kind_molt() {
    let launch = AgentSessionId::from("launch_a");
    let mut before = rimz::testkit::agent_state("claude", "old", jiff::Timestamp::UNIX_EPOCH);
    before.name = Some("coder".into());
    before.launch_id = Some(launch.clone());
    let record = rimz::store::message::MessageRecord::new(
        rimz::WorkspaceId::from_project_root(Path::new("/project")),
        &before,
        "rebase first".into(),
        rimz::store::message::DeliveryGate::Done,
    );
    let target = (
        AgentKind::new_unchecked("codex"),
        AgentSessionId::from("new"),
    );
    let card = resume_queue_card(&target, Some("coder"), Some(&launch));
    assert!(rimz::store::message::queue_head([&record], card, jiff::Timestamp::now()).is_some());
}

#[test]
fn a_later_standing_swap_of_the_launch_supersedes_the_wrapper() {
    let launch = AgentSessionId::from("launch_a");
    let mut current = pane_row("current", Some("launch_a"), OWN_PANE, 10, false);
    current.epoch = 1;
    let mut next = rimz::testkit::agent_state("codex", "launch_swap", jiff::Timestamp::UNIX_EPOCH);
    next.launch_id = Some(launch.clone());
    next.epoch = 2;
    let mut other = pane_row("other", Some("launch_b"), OWN_PANE, 10, false);
    other.epoch = 5;
    let agents = [current, next, other];
    assert!(!later_swap_stood(&agents, &launch, Some(1)));
    let mut agents = agents;
    agents[1].launch_bound = true;
    assert!(later_swap_stood(&agents, &launch, Some(1)));
    assert!(!later_swap_stood(&agents, &launch, Some(2)));
}

/// The incident: the reaper ends an earlier occupant just after the resume
/// stamped its row, so the earlier occupant is the pane's most recently
/// touched row. The wrapper still ends the session it resumed.
#[test]
fn a_resumed_wrapper_ends_its_launch_row_not_a_later_touched_earlier_occupant() {
    let agents = [
        pane_row("resumed", Some("launch_a"), OWN_PANE, 10, false),
        pane_row("earlier", Some("launch_b"), OWN_PANE, 20, true),
    ];
    let request = exit_request(Some("launch_a"), Some("resumed"));
    assert_eq!(ends(&agents, &request).as_deref(), Some("resumed"));
}

#[test]
fn a_fresh_wrapper_ends_its_launch_row_not_a_later_touched_earlier_occupant() {
    let agents = [
        pane_row("fresh", Some("launch_a"), OWN_PANE, 10, false),
        pane_row("earlier", Some("launch_b"), OWN_PANE, 20, true),
    ];
    let request = exit_request(Some("launch_a"), None);
    assert_eq!(ends(&agents, &request).as_deref(), Some("fresh"));
}

/// A superseded wrapper's launch row is bound to the replacement's pane, so
/// it ends nothing, not even the older row still stamped on its own pane.
#[test]
fn a_superseded_wrapper_ends_no_older_row_on_its_own_pane() {
    let agents = [
        pane_row("moved", Some("launch_a"), "tmux:%2", 30, false),
        pane_row("older", Some("launch_b"), OWN_PANE, 20, true),
    ];
    let request = exit_request(Some("launch_a"), Some("moved"));
    assert_eq!(ends(&agents, &request), None);
    assert_eq!(
        exit_end_target(&agents, None, &request),
        None,
        "no pane of its own: any binding supersedes"
    );
}

#[test]
fn a_wrapper_with_no_launch_id_and_no_resume_target_ends_no_pane_occupant() {
    let agents = [pane_row("occupant", Some("launch_b"), OWN_PANE, 20, false)];
    assert_eq!(ends(&agents, &exit_request(None, None)), None);
}

/// A fork-on-resume successor inherits the launch id and replaces the
/// resumed row, which the wrapper's resume target still names.
#[test]
fn a_wrapper_ends_the_live_successor_of_its_resume_target() {
    let agents = [
        pane_row("original", Some("launch_a"), OWN_PANE, 10, true),
        pane_row("successor", Some("launch_a"), OWN_PANE, 15, false),
    ];
    let request = exit_request(Some("launch_a"), Some("original"));
    assert_eq!(ends(&agents, &request).as_deref(), Some("successor"));
}

/// An exact-id resume of a cleared conversation gives one launch two live
/// rows in two panes; each wrapper ends the one on its own pane.
#[test]
fn each_wrapper_of_a_launch_live_in_two_panes_ends_its_own_row() {
    for (here_secs, there_secs) in [(10, 20), (20, 10)] {
        let agents = [
            pane_row("here", Some("launch_a"), OWN_PANE, here_secs, false),
            pane_row("there", Some("launch_a"), "tmux:%2", there_secs, false),
        ];
        let request = exit_request(Some("launch_a"), Some("here"));
        assert_eq!(ends(&agents, &request).as_deref(), Some("here"));
    }
}

/// A swap's wrapper whose reservation never stood ends its own row, never a
/// row at another epoch, even the agent's old session with no pane left.
#[test]
fn a_swap_wrapper_ends_no_row_of_its_launch_at_another_epoch() {
    let mut old = pane_row("sess-old", Some("launch_a"), OWN_PANE, 10, false);
    old.pane = None;
    let mut reservation = pane_row("launch_swap", Some("launch_a"), OWN_PANE, 20, false);
    reservation.pane = None;
    reservation.epoch = 1;
    let mut request = exit_request(Some("launch_a"), None);
    request.identity.params.epoch = Some(1);
    assert_eq!(
        ends(&[old.clone(), reservation], &request).as_deref(),
        Some("launch_swap")
    );

    request.identity.params.epoch = None;
    assert_eq!(ends(&[old], &request).as_deref(), Some("sess-old"));
}

/// A swap's wrapper binds, fails and reads card evidence by its own
/// provisional key, under the agent's launch id (R-wrap-1).
#[test]
fn a_swap_wrapper_keys_its_row_by_its_provisional_key_under_the_launch() {
    let mut request = exit_request(Some("launch_a"), None);
    request.identity.name = Some("coder".to_owned());
    request.identity.row_key = Some("launch_swap".to_owned());
    let identity = exec_launch_identity(&request).unwrap().unwrap();
    assert_eq!(identity.agent_id.as_str(), "launch_swap");
    assert_eq!(identity.launch_id().as_str(), "launch_a");

    request.identity.row_key = None;
    let identity = exec_launch_identity(&request).unwrap().unwrap();
    assert_eq!(
        (identity.agent_id.as_str(), identity.launch_id),
        ("launch_a", None)
    );
}

/// The store writes `launch_and_supervise` makes, in its order, before it spawns a resumed
/// provider: the launch bind, the resume attach, and the resumed registration.
fn resume_start_writes(
    invocation: &ExecInvocationContext<'_>,
    request: &rimz::harness::launch::ExecRequest,
    identity: &LaunchIdentity,
    pane: &rimz::ids::PaneId,
) -> Result<bool> {
    let store = invocation.store()?;
    let session_name = &invocation.workspace.session_name;
    store.bind_agent_launch(identity, session_name, &invocation.cwd, pane, None)?;
    let target = exec_attach_target(request).expect("a resume has an attach target");
    let params = &request.identity.params;
    let attached = store
        .attach_agent_pane(
            &target.0,
            &target.1,
            request
                .identity
                .launch_id
                .as_deref()
                .map(AgentSessionId::from)
                .as_ref(),
            &params.login.clone().unwrap_or_default(),
            session_name,
            pane,
            rimz::store::runtime::current_process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                target.1.as_str(),
            ),
            params.isolation,
            invocation.effective_isolation,
            Some(params),
        )
        .is_ok();
    append_agent_lifecycle_trace(
        invocation,
        &request.identity,
        target.0.clone(),
        target.1.clone(),
        rimz::agents::LifecycleSignal::Registered,
        AGENT_RESUMED_EVENT,
        "agent resume start stamp",
    );
    Ok(attached)
}

#[test]
fn a_resume_without_a_reservation_binds_the_resumed_session_row() {
    use rimz::store::event::{AgentLaunchState, EventKind};

    let mut request = exit_request(Some("sess-1"), Some("sess-2"));
    request.identity.name = Some("coder".to_owned());
    let identity = exec_launch_identity(&request).unwrap().unwrap();
    assert_eq!(identity.agent_id.as_str(), "sess-2");
    assert_eq!(identity.launch_id.as_deref(), Some("sess-1"));
    assert_eq!(identity.launch_id().as_str(), "sess-1");

    // Resuming the root session itself keeps its session id as both row key and launch key.
    let mut root = exit_request(Some("sess-1"), Some("sess-1"));
    root.identity.name = Some("coder".to_owned());
    let identity = exec_launch_identity(&root).unwrap().unwrap();
    assert_eq!(identity.agent_id.as_str(), "sess-1");
    assert_eq!(identity.launch_id, None);
    assert_eq!(identity.launch_id().as_str(), "sess-1");

    // A minted launch id follows the same rule: a resume without a swap reservation keys and
    // binds the resumed session's own row while carrying the minted launch id.
    let mut minted = exit_request(Some("launch_a"), Some("sess-2"));
    minted.identity.name = Some("coder".to_owned());
    let identity = exec_launch_identity(&minted).unwrap().unwrap();
    assert_eq!(identity.agent_id.as_str(), "sess-2");
    assert_eq!(identity.launch_id.as_deref(), Some("launch_a"));
    assert_eq!(identity.launch_id().as_str(), "launch_a");

    let dir = tempfile::tempdir().unwrap();
    let workspace = test_workspace(dir.path());
    let paths = rimz::StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime =
        rimz::RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = rimz::Store::open(paths, runtime).unwrap();
    let invocation = ExecInvocationContext {
        workspace: &workspace,
        cwd: dir.path().to_owned(),
        store: RefCell::new(Some(store.clone())),
        effective_isolation: None,
    };
    let pane = rimz::ids::PaneId::parse("tmux:%2").unwrap();
    assert!(resume_start_writes(&invocation, &minted, &identity, &pane).unwrap());
    assert!(
        store.read_events().unwrap().iter().any(|event| matches!(
            event.kind(),
            EventKind::AgentLaunch(payload)
                if payload.agent_id.as_str() == "sess-2"
                    && payload.launch_id.as_deref() == Some("launch_a")
                    && payload.state == AgentLaunchState::Bound
        )),
        "a reservationless resume must bind keyed by the resumed session row"
    );

    // Adopting an unseen provider session (`plan_provider_resume` -> `resume_command` sends
    // `launch_id = session_id` with `row_key: None`) seeds its row and minted handle from `Bound`.
    let mut unseen = exit_request(Some("sess-unseen"), Some("sess-unseen"));
    unseen.identity.name = Some("minted-otter".to_owned());
    let unseen_id = exec_launch_identity(&unseen).unwrap().unwrap();
    assert_eq!(unseen_id.agent_id.as_str(), "sess-unseen");
    assert_eq!(unseen_id.launch_id, None);
    let unseen_pane = rimz::ids::PaneId::parse("tmux:%5").unwrap();
    let events_before_unseen = store.read_events().unwrap().len();
    assert!(resume_start_writes(&invocation, &unseen, &unseen_id, &unseen_pane).unwrap());
    assert!(
        store.read_events().unwrap()[events_before_unseen..]
            .iter()
            .any(|event| matches!(
                event.kind(),
                EventKind::AgentLaunch(payload)
                    if payload.agent_id.as_str() == "sess-unseen"
                        && payload.launch_id.as_deref() == Some("sess-unseen")
                        && payload.agent_name == "minted-otter"
                        && payload.state == AgentLaunchState::Bound
            )),
        "resuming an unseen provider session must bind its session row"
    );
    let unseen_rows = store.audit_rows().unwrap();
    let unseen_row = unseen_rows
        .iter()
        .find(|agent| agent.agent_id == "sess-unseen")
        .expect("unseen provider session row");
    assert_eq!(unseen_row.name.as_deref(), Some("minted-otter"));
    assert!(!unseen_row.name_explicit);
    assert_eq!(
        unseen_row.pane.as_ref().map(|pane| &pane.pane_id),
        Some(&unseen_pane)
    );
    assert!(unseen_row.ended_at.is_none());

    // An explicit swap reservation row key still overrides the default and writes a launch Bound.
    request.identity.row_key = Some("launch_swap".to_owned());
    let identity = exec_launch_identity(&request).unwrap().unwrap();
    assert_eq!(identity.agent_id.as_str(), "launch_swap");
    assert_eq!(identity.launch_id.as_deref(), Some("sess-1"));
    assert!(resume_start_writes(&invocation, &request, &identity, &pane).unwrap());
    assert!(
        store.read_events().unwrap().iter().any(|event| matches!(
            event.kind(),
            EventKind::AgentLaunch(payload)
                if payload.agent_id.as_str() == "launch_swap"
                    && payload.state == AgentLaunchState::Bound
        )),
        "a resume carrying an explicit swap row_key must bind its reservation"
    );
}

#[test]
fn resuming_a_session_id_launch_revives_only_the_resumed_session() {
    use rimz::agents::{AgentLifecycleObservation, AgentStatus, LifecycleSignal};
    use rimz::store::event::EventKind;

    for epoch in [0_u32, 1_u32] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = test_workspace(dir.path());
        let paths = rimz::StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
        let runtime =
            rimz::RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("rt"))
                .unwrap();
        let store = rimz::Store::open(paths, runtime).unwrap();
        let kind = AgentKind::new_unchecked("codex");
        let old_pane = rimz::ids::PaneId::parse("tmux:%1").unwrap();
        let resume_pane = rimz::ids::PaneId::parse("tmux:%2").unwrap();

        let record = |id: &str, name: &str, signal: LifecycleSignal| {
            let mut observation = AgentLifecycleObservation::new(Some(id.into()), signal);
            observation.pane_id = Some(old_pane.clone());
            observation.agent_name = Some(name.to_owned());
            store
                .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                    session_name: "room",
                    agent_kind: kind.clone(),
                    event_name: "test",
                    observation: &observation,
                    spawned_subagents: &[],
                })
                .unwrap();
        };

        // Hand-started root ends on `%1`.
        record("sess-1", "root-card", LifecycleSignal::Registered);
        record("sess-1", "root-card", LifecycleSignal::Ended);

        // Successor (either linked at epoch 0 or restarted at epoch 1) holds `launch_id = sess-1`
        // and ends on `%1`.
        store
            .attach_agent_pane(
                &kind,
                &AgentSessionId::from("sess-2"),
                Some(&AgentSessionId::from("sess-1")),
                &Default::default(),
                "room",
                &old_pane,
                rimz::pane::RuntimeOwner::new(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    "sess-2",
                    42,
                    Some("start-42".into()),
                ),
                None,
                None,
                Some(&LaunchParams {
                    epoch: (epoch > 0).then_some(epoch),
                    ..LaunchParams::default()
                }),
            )
            .unwrap();
        record("sess-2", "successor-card", LifecycleSignal::Registered);
        record("sess-2", "successor-card", LifecycleSignal::Ended);

        let events_before = store.read_events().unwrap().len();
        let mut request = exit_request(Some("sess-1"), Some("sess-2"));
        request.identity.name = Some("successor-card".to_owned());
        request.identity.params.epoch = (epoch > 0).then_some(epoch);
        let identity = exec_launch_identity(&request).unwrap().unwrap();
        let invocation = ExecInvocationContext {
            workspace: &workspace,
            cwd: dir.path().to_owned(),
            store: RefCell::new(Some(store.clone())),
            effective_isolation: None,
        };
        assert!(resume_start_writes(&invocation, &request, &identity, &resume_pane).unwrap());
        let written = store.read_events().unwrap();
        let launch_events: Vec<_> = written[events_before..]
            .iter()
            .filter_map(|event| match event.kind() {
                EventKind::AgentLaunch(payload) => Some(payload),
                _ => None,
            })
            .collect();
        assert_eq!(
            launch_events.len(),
            1,
            "epoch {epoch}: resume must write one agent.launched Bound event"
        );
        assert_eq!(launch_events[0].agent_id.as_str(), "sess-2");
        assert_eq!(launch_events[0].launch_id.as_deref(), Some("sess-1"));
        assert_eq!(
            launch_events[0].state,
            rimz::store::event::AgentLaunchState::Bound
        );

        let rows = store.audit_rows().unwrap();
        let root = rows
            .iter()
            .find(|agent| agent.agent_id == "sess-1")
            .expect("root row");
        let resumed = rows
            .iter()
            .find(|agent| agent.agent_id == "sess-2")
            .expect("resumed row");
        assert!(
            root.ended_at.is_some(),
            "epoch {epoch}: resuming sess-2 must not revive predecessor sess-1"
        );
        assert_eq!(
            root.pane.as_ref().map(|pane| &pane.pane_id),
            Some(&old_pane),
            "epoch {epoch}: predecessor must stay on its old pane"
        );
        assert_eq!(root.epoch, 0, "epoch {epoch}: predecessor epoch stays 0");
        assert!(
            resumed.ended_at.is_none(),
            "epoch {epoch}: resumed session must revive"
        );
        assert_eq!(
            resumed.pane.as_ref().map(|pane| &pane.pane_id),
            Some(&resume_pane),
            "epoch {epoch}: resumed session must attach the resume pane"
        );
        assert_eq!(resumed.launch_id.as_deref(), Some("sess-1"));
        assert_eq!(resumed.epoch, epoch);

        assert!(
            !mark_launch_failed_if_provisional(&invocation, Some(&identity)),
            "epoch {epoch}: a real resumed session must never be marked Failed as provisional"
        );
        let after = store.audit_rows().unwrap();
        let resumed_after = after
            .iter()
            .find(|agent| agent.agent_id == "sess-2")
            .expect("resumed row");
        assert_ne!(resumed_after.status, AgentStatus::Failed);
    }
}

#[test]
fn resuming_a_minted_launch_after_provisional_restart_places_the_session_row() {
    use rimz::agents::{AgentLifecycleObservation, AgentStatus, LifecycleSignal};
    use rimz::store::event::EventKind;
    use rimz::store::writer::{AgentLaunchName, AgentLaunchRequest, AgentLaunchScope, LaunchLogin};

    let dir = tempfile::tempdir().unwrap();
    let workspace = test_workspace(dir.path());
    let paths = rimz::StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime =
        rimz::RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = rimz::Store::open(paths, runtime).unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let old_pane = rimz::ids::PaneId::parse("tmux:%1").unwrap();
    let swap_pane = rimz::ids::PaneId::parse("tmux:%2").unwrap();
    let resume_pane = rimz::ids::PaneId::parse("tmux:%3").unwrap();
    let scope = AgentLaunchScope {
        session_name: "room".to_owned(),
        cwd: dir.path().to_path_buf(),
        branch: None,
        description: None,
    };
    let launch_req = |id: &str, name: AgentLaunchName| AgentLaunchRequest {
        kind: kind.clone(),
        login: LaunchLogin::RoomDefault,
        agent_id: AgentSessionId::from(id),
        name,
        launch: LaunchParams::default(),
        run_id: None,
        prompt: None,
    };

    // 1. Minted launch L starts and binds on `%1`, staying provisional (no provider session yet).
    let initial = store
        .begin_agent_launch_batch(
            &[launch_req(
                "launch_a",
                AgentLaunchName::Explicit("otter".into()),
            )],
            scope.clone(),
        )
        .unwrap();
    store
        .bind_agent_launch(
            initial.single_identity().unwrap(),
            "room",
            dir.path(),
            &old_pane,
            None,
        )
        .unwrap();
    let provisional = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|agent| agent.agent_id == "launch_a")
        .cloned()
        .expect("provisional launch row");

    // 2. Restart/molt while provisional: reserve swap K at epoch 1, bind K on `%2`, end L on `%1`.
    let swap = store
        .begin_agent_swap(
            &provisional,
            &launch_req("launch_swap", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap();
    let swap_identity = swap.single_identity().unwrap();
    assert_eq!(swap_identity.launch.epoch, Some(1));
    store
        .bind_agent_launch(swap_identity, "room", dir.path(), &swap_pane, None)
        .unwrap();

    let mut end_provisional =
        AgentLifecycleObservation::new(Some("launch_a".into()), LifecycleSignal::Ended);
    end_provisional.pane_id = Some(old_pane.clone());
    end_provisional.launch_id = Some("launch_a".into());
    store
        .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
            session_name: "room",
            agent_kind: kind.clone(),
            event_name: "test",
            observation: &end_provisional,
            spawned_subagents: &[],
        })
        .unwrap();

    // 3. Replacement registers session S stamped with L at epoch 1 (absorbing K) and finishes a
    //    turn.
    let record_session = |signal: LifecycleSignal| {
        let mut observation = AgentLifecycleObservation::new(Some("sess-1".into()), signal);
        observation.pane_id = Some(swap_pane.clone());
        observation.launch_id = Some("launch_a".into());
        observation.launch.epoch = Some(1);
        store
            .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                session_name: "room",
                agent_kind: kind.clone(),
                event_name: "test",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
    };
    record_session(LifecycleSignal::Registered);
    record_session(LifecycleSignal::TurnStarted { turn_id: None });
    record_session(LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: false,
        turn_id: None,
    });

    let before_rows = store.audit_rows().unwrap();
    let prior_session = before_rows
        .iter()
        .find(|agent| agent.agent_id == "sess-1")
        .cloned()
        .expect("replacement session row");
    assert_eq!(prior_session.launch_id.as_deref(), Some("launch_a"));
    assert_eq!(prior_session.epoch, 1);
    let prior_turn_ended_at = prior_session.turn_ended_at;
    assert!(
        prior_turn_ended_at.is_some(),
        "completed turn must stamp turn_ended_at before resume"
    );
    assert!(
        before_rows
            .iter()
            .any(|agent| agent.agent_id == "launch_a" && agent.ended_at.is_some()),
        "provisional launch L must survive as an ended provisional row"
    );
    assert!(
        !before_rows
            .iter()
            .any(|agent| agent.agent_id == "launch_swap"),
        "swap reservation K must be absorbed into sess-1"
    );

    // 4. Resume S under L at epoch 1 with no swap reservation (`row_key: None`) through the
    // wrapper's recording path.
    let events_before = store.read_events().unwrap().len();
    let mut request = exit_request(Some("launch_a"), Some("sess-1"));
    request.kind = kind.clone();
    request.identity.name = Some("otter".to_owned());
    request.identity.name_explicit = true;
    request.identity.params.epoch = Some(1);
    let identity = exec_launch_identity(&request).unwrap().unwrap();
    let invocation = ExecInvocationContext {
        workspace: &workspace,
        cwd: dir.path().to_owned(),
        store: RefCell::new(Some(store.clone())),
        effective_isolation: None,
    };
    assert!(resume_start_writes(&invocation, &request, &identity, &resume_pane).unwrap());
    let written = store.read_events().unwrap();
    let launch_events: Vec<_> = written[events_before..]
        .iter()
        .filter_map(|event| match event.kind() {
            EventKind::AgentLaunch(payload) => Some(payload),
            _ => None,
        })
        .collect();
    assert_eq!(
        launch_events.len(),
        1,
        "resume must write one agent.launched Bound event"
    );
    assert_eq!(launch_events[0].agent_id.as_str(), "sess-1");
    assert_eq!(launch_events[0].launch_id.as_deref(), Some("launch_a"));
    assert_eq!(
        launch_events[0].state,
        rimz::store::event::AgentLaunchState::Bound
    );

    let rows = store.audit_rows().unwrap();
    let provisional_after = rows
        .iter()
        .find(|agent| agent.agent_id == "launch_a")
        .expect("ended provisional launch row");
    let resumed = rows
        .iter()
        .find(|agent| agent.agent_id == "sess-1")
        .expect("resumed session row");
    assert!(
        provisional_after.ended_at.is_some(),
        "resuming sess-1 must keep provisional launch L ended"
    );
    assert_eq!(
        provisional_after.pane.as_ref().map(|pane| &pane.pane_id),
        Some(&old_pane),
        "provisional launch L must stay on its old pane"
    );
    assert_eq!(provisional_after.epoch, 0);
    assert!(
        resumed.ended_at.is_none(),
        "resumed session must stay unended"
    );
    assert_eq!(
        resumed.pane.as_ref().map(|pane| &pane.pane_id),
        Some(&resume_pane),
        "resumed session must attach on the resume pane"
    );
    assert_eq!(resumed.launch_id.as_deref(), Some("launch_a"));
    assert_eq!(resumed.epoch, 1);
    assert_eq!(
        resumed.turn_ended_at, prior_turn_ended_at,
        "fold must ignore Bound over an existing session row so turn_ended_at survives"
    );
    assert_eq!(resumed.name.as_deref(), Some("otter"));
    assert!(resumed.name_explicit);

    assert!(
        !mark_launch_failed_if_provisional(&invocation, Some(&identity)),
        "a real resumed session must never be marked Failed as provisional"
    );
    let after = store.audit_rows().unwrap();
    let resumed_after = after
        .iter()
        .find(|agent| agent.agent_id == "sess-1")
        .expect("resumed session row");
    assert_ne!(resumed_after.status, AgentStatus::Failed);

    // 5. A swap resume carrying a cancelled reservation (`row_key: Some(K)`) still refuses.
    let cancelled_swap = store
        .begin_agent_swap(
            &prior_session,
            &launch_req("launch_cancelled", AgentLaunchName::Mint),
            scope,
        )
        .unwrap();
    let cancelled_epoch = cancelled_swap.single_identity().unwrap().launch.epoch;
    assert_eq!(cancelled_epoch, Some(2));
    assert!(
        store
            .cancel_unbound_agent_launch(
                &kind,
                &AgentSessionId::from("launch_cancelled"),
                "room",
                dir.path(),
            )
            .unwrap()
    );
    let mut cancelled_req = exit_request(Some("launch_a"), Some("sess-1"));
    cancelled_req.kind = kind;
    cancelled_req.identity.name = Some("otter".to_owned());
    cancelled_req.identity.row_key = Some("launch_cancelled".to_owned());
    cancelled_req.identity.params.epoch = cancelled_epoch;
    let cancelled_id = exec_launch_identity(&cancelled_req).unwrap().unwrap();
    let cancelled_pane = rimz::ids::PaneId::parse("tmux:%4").unwrap();
    let err = resume_start_writes(&invocation, &cancelled_req, &cancelled_id, &cancelled_pane)
        .expect_err("a cancelled swap reservation must still refuse to bind");
    assert!(
        err.to_string()
            .contains("this restart or molt was cancelled or failed before its replacement bound"),
        "{err:#}"
    );
}

/// A reservationless resume must leave the session's turn ids, epoch, and handle
/// (even when another row of the launch owns the handle) intact, and a stale
/// lower-epoch resume must not lower epoch or repoint the pane.
#[test]
fn reservationless_resume_preserves_turn_ids_epoch_and_shared_handle_and_ignores_stale_epoch() {
    use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};
    use rimz::store::event::{AgentLaunchState, EventKind};
    use rimz::store::writer::{AgentLaunchName, AgentLaunchRequest, AgentLaunchScope, LaunchLogin};

    let dir = tempfile::tempdir().unwrap();
    let workspace = test_workspace(dir.path());
    let paths = rimz::StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime =
        rimz::RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = rimz::Store::open(paths, runtime).unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let pane_0 = rimz::ids::PaneId::parse("tmux:%1").unwrap();
    let pane_2 = rimz::ids::PaneId::parse("tmux:%2").unwrap();
    let pane_3 = rimz::ids::PaneId::parse("tmux:%3").unwrap();
    let pane_4 = rimz::ids::PaneId::parse("tmux:%4").unwrap();
    let stale_pane = rimz::ids::PaneId::parse("tmux:%9").unwrap();
    let scope = AgentLaunchScope {
        session_name: "room".to_owned(),
        cwd: dir.path().to_path_buf(),
        branch: None,
        description: None,
    };
    let launch_req = |id: &str, name: AgentLaunchName| AgentLaunchRequest {
        kind: kind.clone(),
        login: LaunchLogin::RoomDefault,
        agent_id: AgentSessionId::from(id),
        name,
        launch: LaunchParams::default(),
        run_id: None,
        prompt: None,
    };
    let record_lifecycle = |session_id: &str,
                            pane: &rimz::ids::PaneId,
                            epoch: Option<u32>,
                            signal: LifecycleSignal| {
        let mut observation = AgentLifecycleObservation::new(Some(session_id.into()), signal);
        observation.pane_id = Some(pane.clone());
        observation.launch_id = Some("launch_a".into());
        observation.launch.epoch = epoch;
        store
            .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                session_name: "room",
                agent_kind: kind.clone(),
                event_name: "test",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
    };

    // 1. Minted launch `launch_a` registers epoch-0 session `sess-0` ("otter", explicit),
    // completes two turns with explicit turn ids, and ends.
    let initial = store
        .begin_agent_launch_batch(
            &[launch_req(
                "launch_a",
                AgentLaunchName::Explicit("otter".into()),
            )],
            scope.clone(),
        )
        .unwrap();
    store
        .bind_agent_launch(
            initial.single_identity().unwrap(),
            "room",
            dir.path(),
            &pane_0,
            None,
        )
        .unwrap();
    record_lifecycle("sess-0", &pane_0, None, LifecycleSignal::Registered);
    record_lifecycle(
        "sess-0",
        &pane_0,
        None,
        LifecycleSignal::TurnStarted {
            turn_id: Some("s0-turn-1".into()),
        },
    );
    record_lifecycle(
        "sess-0",
        &pane_0,
        None,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: Some("s0-turn-1".into()),
        },
    );
    record_lifecycle(
        "sess-0",
        &pane_0,
        None,
        LifecycleSignal::TurnStarted {
            turn_id: Some("s0-turn-2".into()),
        },
    );
    record_lifecycle(
        "sess-0",
        &pane_0,
        None,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: Some("s0-turn-2".into()),
        },
    );

    let sess_0_before = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|agent| agent.agent_id == "sess-0")
        .cloned()
        .expect("sess-0 row");
    assert_eq!(sess_0_before.name.as_deref(), Some("otter"));
    assert!(sess_0_before.name_explicit);
    assert_eq!(sess_0_before.started_turn_id.as_deref(), Some("s0-turn-2"));
    assert_eq!(
        sess_0_before.superseded_turn_id.as_deref(),
        Some("s0-turn-1")
    );
    assert!(sess_0_before.turn_ended_at.is_some());

    // 2. Molt/swap to `sess-1` at epoch 1 (taking handle "otter"), end `sess-0` on `%1`,
    // run two turns with turn ids, then same-session restart `sess-1` to epoch 2 on `%2`.
    let swap_1 = store
        .begin_agent_swap(
            &sess_0_before,
            &launch_req("launch_swap_1", AgentLaunchName::Mint),
            scope.clone(),
        )
        .unwrap();
    store
        .bind_agent_launch(
            swap_1.single_identity().unwrap(),
            "room",
            dir.path(),
            &pane_2,
            None,
        )
        .unwrap();
    record_lifecycle("sess-0", &pane_0, None, LifecycleSignal::Ended);
    record_lifecycle("sess-1", &pane_2, Some(1), LifecycleSignal::Registered);
    record_lifecycle(
        "sess-1",
        &pane_2,
        Some(1),
        LifecycleSignal::TurnStarted {
            turn_id: Some("s1-turn-1".into()),
        },
    );
    record_lifecycle(
        "sess-1",
        &pane_2,
        Some(1),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: Some("s1-turn-1".into()),
        },
    );
    record_lifecycle(
        "sess-1",
        &pane_2,
        Some(1),
        LifecycleSignal::TurnStarted {
            turn_id: Some("s1-turn-2".into()),
        },
    );
    record_lifecycle(
        "sess-1",
        &pane_2,
        Some(1),
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: Some("s1-turn-2".into()),
        },
    );

    let sess_1_epoch_1 = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|agent| agent.agent_id == "sess-1")
        .cloned()
        .expect("sess-1 epoch 1 row");
    let swap_2 = store
        .begin_agent_swap(
            &sess_1_epoch_1,
            &launch_req("launch_swap_2", AgentLaunchName::Mint),
            scope,
        )
        .unwrap();
    let swap_2_id = swap_2.single_identity().unwrap();
    assert_eq!(swap_2_id.launch.epoch, Some(2));
    store
        .bind_agent_launch(swap_2_id, "room", dir.path(), &pane_2, None)
        .unwrap();
    store
        .attach_agent_pane(
            &kind,
            &AgentSessionId::from("sess-1"),
            Some(&AgentSessionId::from("launch_a")),
            &Default::default(),
            "room",
            &pane_2,
            rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                "sess-1",
                99,
                Some("start-99".into()),
            ),
            None,
            None,
            Some(&LaunchParams {
                epoch: Some(2),
                ..LaunchParams::default()
            }),
        )
        .unwrap();
    let sess_1_before = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|agent| agent.agent_id == "sess-1")
        .cloned()
        .expect("sess-1 epoch 2 row");
    assert_eq!(sess_1_before.epoch, 2);
    assert_eq!(sess_1_before.name.as_deref(), Some("otter"));
    assert!(sess_1_before.name_explicit);
    assert_eq!(sess_1_before.started_turn_id.as_deref(), Some("s1-turn-2"));
    assert_eq!(
        sess_1_before.superseded_turn_id.as_deref(),
        Some("s1-turn-1")
    );
    assert!(sess_1_before.turn_ended_at.is_some());

    let invocation = ExecInvocationContext {
        workspace: &workspace,
        cwd: dir.path().to_owned(),
        store: RefCell::new(Some(store.clone())),
        effective_isolation: None,
    };

    // 3. A stale epoch-1 reservationless resume of `sess-1` writes Bound but must not lower epoch
    // or repoint pane.
    let events_before_stale = store.read_events().unwrap().len();
    let mut stale_req = exit_request(Some("launch_a"), Some("sess-1"));
    stale_req.kind = kind.clone();
    stale_req.identity.name = Some("otter".to_owned());
    stale_req.identity.name_explicit = true;
    stale_req.identity.params.epoch = Some(1);
    let stale_id = exec_launch_identity(&stale_req).unwrap().unwrap();
    resume_start_writes(&invocation, &stale_req, &stale_id, &stale_pane).unwrap();
    assert!(
        store.read_events().unwrap()[events_before_stale..]
            .iter()
            .any(|event| matches!(
                event.kind(),
                EventKind::AgentLaunch(payload)
                    if payload.agent_id.as_str() == "sess-1"
                        && payload.state == AgentLaunchState::Bound
            )),
        "stale resume must write Bound (the fold ignores it)"
    );
    let after_stale = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|agent| agent.agent_id == "sess-1")
        .cloned()
        .expect("sess-1 after stale resume");
    assert_eq!(
        after_stale.epoch, 2,
        "stale lower-epoch resume must not lower epoch"
    );
    assert_eq!(
        after_stale.pane.as_ref().map(|pane| &pane.pane_id),
        Some(&pane_2),
        "stale lower-epoch resume must not repoint the pane"
    );
    assert_eq!(after_stale.started_turn_id.as_deref(), Some("s1-turn-2"));
    assert_eq!(after_stale.superseded_turn_id.as_deref(), Some("s1-turn-1"));
    assert_eq!(after_stale.turn_ended_at, sess_1_before.turn_ended_at);

    // 4. A current-epoch (epoch 2) reservationless resume of `sess-1` writes Bound and moves the
    // pane while keeping turn ids, turn_ended_at, epoch, and handle.
    let events_before_current = store.read_events().unwrap().len();
    let mut current_req = exit_request(Some("launch_a"), Some("sess-1"));
    current_req.kind = kind.clone();
    current_req.identity.name = Some("otter".to_owned());
    current_req.identity.name_explicit = true;
    current_req.identity.params.epoch = Some(2);
    let current_id = exec_launch_identity(&current_req).unwrap().unwrap();
    resume_start_writes(&invocation, &current_req, &current_id, &pane_3).unwrap();
    assert!(
        store.read_events().unwrap()[events_before_current..]
            .iter()
            .any(|event| matches!(
                event.kind(),
                EventKind::AgentLaunch(payload)
                    if payload.agent_id.as_str() == "sess-1"
                        && payload.state == AgentLaunchState::Bound
            )),
        "current-epoch resume must write Bound (the fold ignores it)"
    );
    let after_current = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|agent| agent.agent_id == "sess-1")
        .cloned()
        .expect("sess-1 after current resume");
    assert_eq!(after_current.epoch, 2);
    assert_eq!(
        after_current.pane.as_ref().map(|pane| &pane.pane_id),
        Some(&pane_3)
    );
    assert_eq!(after_current.started_turn_id.as_deref(), Some("s1-turn-2"));
    assert_eq!(
        after_current.superseded_turn_id.as_deref(),
        Some("s1-turn-1")
    );
    assert_eq!(after_current.turn_ended_at, sess_1_before.turn_ended_at);
    assert_eq!(after_current.name.as_deref(), Some("otter"));
    assert!(after_current.name_explicit);

    // 5. Resuming ended epoch-0 `sess-0` (epoch: None, as `resume_command` encodes epoch 0)
    // while epoch-2 `sess-1` owns handle "otter" writes Bound yet keeps `sess-0`'s handle,
    // name_explicit, epoch 0, turn ids, and turn_ended_at.
    let events_before_epoch0 = store.read_events().unwrap().len();
    let mut epoch0_req = exit_request(Some("launch_a"), Some("sess-0"));
    epoch0_req.kind = kind;
    epoch0_req.identity.name = Some("otter".to_owned());
    epoch0_req.identity.name_explicit = true;
    epoch0_req.identity.params.epoch = None;
    let epoch0_id = exec_launch_identity(&epoch0_req).unwrap().unwrap();
    resume_start_writes(&invocation, &epoch0_req, &epoch0_id, &pane_4).unwrap();
    assert!(
        store.read_events().unwrap()[events_before_epoch0..]
            .iter()
            .any(|event| matches!(
                event.kind(),
                EventKind::AgentLaunch(payload)
                    if payload.agent_id.as_str() == "sess-0"
                        && payload.state == AgentLaunchState::Bound
            )),
        "epoch-0 resume must write Bound (the fold ignores it)"
    );
    let rows = store.audit_rows().unwrap();
    let s0 = rows
        .iter()
        .find(|agent| agent.agent_id == "sess-0")
        .expect("sess-0 after epoch-0 resume");
    let s1 = rows
        .iter()
        .find(|agent| agent.agent_id == "sess-1")
        .expect("sess-1 after epoch-0 resume");
    assert!(s0.ended_at.is_none(), "resumed epoch-0 session must revive");
    assert_eq!(s0.pane.as_ref().map(|pane| &pane.pane_id), Some(&pane_4));
    assert_eq!(s0.epoch, 0);
    assert_eq!(
        s0.name.as_deref(),
        Some("otter"),
        "shared handle owned by epoch-2 successor must survive an epoch-0 resume"
    );
    assert!(
        s0.name_explicit,
        "explicit handle provenance must survive an epoch-0 resume"
    );
    assert_eq!(s0.started_turn_id.as_deref(), Some("s0-turn-2"));
    assert_eq!(s0.superseded_turn_id.as_deref(), Some("s0-turn-1"));
    assert_eq!(s0.turn_ended_at, sess_0_before.turn_ended_at);
    assert_eq!(s1.epoch, 2);
    assert_eq!(s1.pane.as_ref().map(|pane| &pane.pane_id), Some(&pane_3));
    assert_eq!(s1.name.as_deref(), Some("otter"));
}

#[test]
fn a_wrapper_still_ends_its_launch_row_after_the_reaper_ended_it() {
    let agents = [
        pane_row("resumed", Some("launch_a"), OWN_PANE, 10, true),
        pane_row("earlier", Some("launch_b"), OWN_PANE, 20, true),
    ];
    let request = exit_request(Some("launch_a"), Some("resumed"));
    let own = rimz::ids::PaneId::parse(OWN_PANE).expect("normalized pane id");
    assert_eq!(
        exit_end_target(&agents, Some(&own), &request),
        Some(EndedSession {
            kind: AgentKind::new_unchecked("codex"),
            agent_id: AgentSessionId::from("resumed"),
            name: Some("name-resumed".to_owned()),
            is_child_session: false,
        })
    );
}

/// The reporter's workspace, scoped to a fixture's own tempdir.
pub(super) fn test_workspace(root: &std::path::Path) -> rimz::ResolvedWorkspace {
    rimz::ResolvedWorkspace {
        workspace_id: rimz::WorkspaceId::from_project_root(root),
        project_root: root.to_owned(),
        cwd_project_root: None,
        root_class: rimz::workspace::RootClass::Directory,
        worktree_root: root.to_owned(),
        worktree_branch: None,
        session_name: "room".to_owned(),
        mux_hint: None,
    }
}

#[test]
fn only_terminal_subagent_resumes_await_reopening() {
    use rimz::harness::launch::{ExecAction, ExecRequest};
    use rimz::store::run::{RunRecord, RunStatus};

    let mut request = ExecRequest {
        result_file: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked("codex"),
        action: ExecAction::Resume {
            session_id: "child".into(),
            extra_args: Vec::new(),
        },
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        machine_teams: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        provider_account: Default::default(),
        run_id: None,
        worktree_path: None,
        close_pane_on_exit: false,
        exit_on_run_completion: false,
        subagent: true,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: Default::default(),
    };
    let mut record = RunRecord::new(
        rimz::WorkspaceId::from_project_root(Path::new("/project")),
        request.kind.clone(),
        PermissionMode::Auto,
        "work".into(),
        Path::new("/project").into(),
    );
    record.status = RunStatus::Completed;
    record.follow_ups = 7;
    assert_eq!(
        resumed_run_follow_ups(&request, &record),
        None,
        "promptless reopen takes no reopen hold (R5)"
    );
    request.follow_up_message = Some(rimz::ids::MessageId::new());
    assert_eq!(resumed_run_follow_ups(&request, &record), Some(7));
    request.subagent = false;
    assert_eq!(resumed_run_follow_ups(&request, &record), None);
    request.subagent = true;
    record.status = RunStatus::Running;
    assert_eq!(resumed_run_follow_ups(&request, &record), None);
    record.status = RunStatus::Completed;
    for action in [
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
        ExecAction::Fork {
            session_id: "child".into(),
            extra_args: Vec::new(),
        },
    ] {
        request.action = action;
        assert_eq!(resumed_run_follow_ups(&request, &record), None);
    }
}

#[test]
fn parent_watchdog_covers_every_subagent_but_not_peers() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = test_workspace(dir.path());
    let paths = rimz::StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
    let runtime =
        rimz::RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("rt")).unwrap();
    let store = rimz::Store::open(paths, runtime).unwrap();
    let mut record = rimz::store::run::RunRecord::new(
        workspace.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "work".into(),
        dir.path().into(),
    );
    let mut request = minimal_exec_request(
        "codex",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    request.subagent = true;
    let context = RunExecContext {
        run_id: record.run_id.clone(),
        store,
        session_name: "room".into(),
        workspace,
    };
    let identity = LaunchIdentity {
        launch_id: None,
        kind: request.kind.clone(),
        agent_id: "child-launch".into(),
        name: "child".into(),
        name_explicit: false,
        launch: rimz::agents::LaunchParams::default(),
        run_id: None,
        prompt: None,
    };
    assert!(
        subagent_parent_watchdog(&request, Some(&context), Some(&identity)).is_some(),
        "an unresolved parent must keep its watchdog backstop"
    );
    for id in ["parent", "child-launch"] {
        let mut observation = rimz::agents::AgentLifecycleObservation::new(
            Some(id.into()),
            rimz::agents::LifecycleSignal::Registered,
        );
        if id == "child-launch" {
            observation.launch.parent_agent_id = Some("parent".into());
            observation.launch.parent_agent_kind = Some(request.kind.clone());
            observation.launch.launch_depth = Some(1);
        }
        context
            .store
            .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                session_name: "room",
                agent_kind: request.kind.clone(),
                event_name: "test",
                observation: &observation,
                spawned_subagents: &[],
            })
            .unwrap();
    }
    let admitted = |record: &rimz::store::run::RunRecord| {
        rimz::harness::run::create(context.store.paths(), record).unwrap();
        subagent_parent_watchdog(&request, Some(&context), Some(&identity)).is_some()
    };
    assert!(admitted(&record), "an attached child watches its parent");
    record.report_to = rimz::store::run::ReportTo::Nobody;
    assert!(
        admitted(&record),
        "a legacy nobody child watches its parent"
    );
    record.report_to = rimz::store::run::ReportTo::Launcher;
    record.keep = true;
    assert!(admitted(&record), "a kept child watches its parent");
    request.subagent = false;
    assert!(
        subagent_parent_watchdog(&request, Some(&context), Some(&identity)).is_none(),
        "a peer keeps its independent lifecycle"
    );
}

fn parse_exec_request(input: &ExecRequest) -> ExecRequest {
    let dir = tempfile::tempdir().expect("temp dir");
    let runtime = rimz::RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
        .expect("runtime");
    let argv = rimz::harness::launch::exec_argv(Path::new("/bin/rimz"), &runtime, input)
        .expect("render exec argv");
    let parsed = crate::cli::Cli::try_parse_from(argv).expect("parse rendered exec argv");
    let Some(crate::cli::Subcmd::Agents(args)) = parsed.subcommand else {
        panic!("expected agents subcommand");
    };
    let Some(AgentsSubcmd::Exec(args)) = args.command else {
        panic!("expected exec subcommand");
    };
    decode_exec_envelope(&args)
        .expect("decode exec request")
        .materialize()
        .expect("materialize exec prompt")
}

pub(super) fn minimal_exec_request(kind: &str, action: ExecAction) -> ExecRequest {
    ExecRequest {
        result_file: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked(kind),
        action,
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        machine_teams: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        provider_account: ProviderAccountState::Unbound,
        run_id: None,
        worktree_path: None,
        close_pane_on_exit: false,
        exit_on_run_completion: false,
        subagent: false,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: ExecIdentity::default(),
    }
}

fn resume_or_fork_contract(action: &ExecAction) -> (&str, &str, &[String]) {
    use ExecAction::{Fork, Launch, Pick, Resume};

    match action {
        Resume {
            session_id,
            extra_args,
        } => ("resume", session_id, extra_args),
        Fork {
            session_id,
            extra_args,
        } => ("fork", session_id, extra_args),
        Launch { .. } | Pick { .. } => panic!("expected resume or fork"),
    }
}

#[test]
fn picker_consumes_launch_identity_without_attaching_a_session() {
    let action = serde_json::from_value::<ExecAction>(
        serde_json::json!({"action": "pick", "extra_args": []}),
    );
    assert!(action.is_ok(), "picker action must decode: {action:?}");
    let mut request = minimal_exec_request("claude", action.unwrap());
    request.identity.launch_id = Some("launch_picker".into());
    assert!(exec_launch_identity(&request).is_err());
    request.identity.name = Some("minted-handle".into());
    let identity = exec_launch_identity(&request).unwrap().unwrap();
    assert_eq!(identity.agent_id.as_str(), "launch_picker");
    assert_eq!(identity.name, "minted-handle");
    assert_eq!(identity.prompt, None);
    assert_eq!(exec_attach_target(&request), None);
}

#[test]
fn picker_binding_evidence_survives_session_end() {
    for bound in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = test_workspace(dir.path());
        let paths = rimz::StatePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
        let runtime =
            rimz::RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).unwrap();
        let store = rimz::Store::open(paths, runtime).unwrap();
        let identity = LaunchIdentity {
            launch_id: None,
            kind: AgentKind::new_unchecked("codex"),
            agent_id: "launch_picker".into(),
            name: "picker".into(),
            name_explicit: false,
            launch: Default::default(),
            run_id: None,
            prompt: None,
        };
        let pane = rimz::ids::PaneId::parse("tmux:%1").unwrap();
        store
            .bind_agent_launch(&identity, "room", dir.path(), &pane, None)
            .unwrap();
        let invocation = ExecInvocationContext {
            workspace: &workspace,
            cwd: dir.path().to_owned(),
            store: RefCell::new(Some(store.clone())),
            effective_isolation: None,
        };
        assert_eq!(picker_session_bound(&invocation, &identity), Some(false));
        let session = if bound {
            AgentSessionId::from("provider-session")
        } else {
            identity.agent_id.clone()
        };
        let observe = |signal, event_name| {
            let mut observation =
                rimz::agents::AgentLifecycleObservation::new(Some(session.clone()), signal);
            observation.pane_id = Some(pane.clone());
            observation.agent_name = Some(identity.name.clone());
            store
                .append_agent_lifecycle(rimz::store::writer::AgentLifecycleIntent {
                    session_name: "room",
                    agent_kind: identity.kind.clone(),
                    event_name,
                    observation: &observation,
                    spawned_subagents: &[],
                })
                .unwrap();
        };
        if bound {
            observe(rimz::agents::LifecycleSignal::Registered, "SessionStart");
        }
        assert_eq!(picker_session_bound(&invocation, &identity), Some(bound));
        observe(rimz::agents::LifecycleSignal::Ended, "SessionEnd");
        assert!(
            !store
                .snapshot_cached()
                .unwrap()
                .agents
                .iter()
                .any(|agent| agent.agent_id == session),
            "ended roots are absent from the live snapshot"
        );
        assert_eq!(
            picker_session_bound(&invocation, &identity),
            Some(bound),
            "a durable end must not change whether a provider session bound"
        );
    }
}

fn bare_exec_args() -> ExecRequest {
    ExecRequest {
        result_file: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked("codex"),
        action: ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        machine_teams: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        provider_account: ProviderAccountState::Unbound,
        run_id: None,
        worktree_path: None,
        close_pane_on_exit: false,
        exit_on_run_completion: false,
        subagent: false,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: ExecIdentity {
            name: Some("lucid-atlas".to_owned()),
            launch_id: Some("launch_0123456789abcdef0123456789abcdef".to_owned()),
            ..ExecIdentity::default()
        },
    }
}

#[test]
fn exec_accepts_one_legacy_or_file_request_and_decodes_the_same_envelope() {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        rimz::RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    let request = bare_exec_args();
    let argv =
        rimz::harness::launch::exec_argv(Path::new("/bin/rimz"), &runtime, &request).unwrap();
    let path = argv.last().unwrap();
    let payload = std::fs::read_to_string(path).unwrap();
    let base = ["rimz", "agents", "exec", "codex"];
    let legacy =
        crate::cli::Cli::try_parse_from(base.into_iter().chain(["--request", payload.as_str()]));
    assert!(
        legacy.is_ok(),
        "a pre-upgrade wrapper must still parse: {legacy:?}"
    );
    let exec_args = |cli: crate::cli::Cli| {
        let Some(crate::cli::Subcmd::Agents(args)) = cli.subcommand else {
            panic!("expected agents subcommand");
        };
        let Some(AgentsSubcmd::Exec(args)) = args.command else {
            panic!("expected exec subcommand");
        };
        args
    };
    let legacy = exec_args(legacy.unwrap());
    let file = exec_args(crate::cli::Cli::try_parse_from(&argv).unwrap());
    assert_eq!(decode_exec_envelope(&legacy).unwrap().request(), &request);
    assert_eq!(decode_exec_envelope(&file).unwrap().request(), &request);
    assert!(crate::cli::Cli::try_parse_from(base).is_err());
    assert!(
        crate::cli::Cli::try_parse_from(base.into_iter().chain([
            "--request",
            payload.as_str(),
            "--request-file",
            path.as_str(),
        ]))
        .is_err()
    );
}

#[test]
fn exec_argv_round_trips_identity_actions_and_bindings() {
    let launch_extra = vec!["--dangerously-skip-permissions".to_owned()];
    let input_params = LaunchParams {
        profile: Some("planner".to_owned()),
        mode: Some(PermissionMode::Yolo),
        role: Some("coder".to_owned()),
        model: Some("opus".to_owned()),
        effort: Some("high".to_owned()),
        budget: Some("$12.50/day".to_owned()),
        team: Some("forge".to_owned()),
        launch_group: Some("launch_group_1".to_owned()),
        launch_ordinal: Some(2),
        lane: Some(design_lane()),
        kind_ordinal: None,
        ..LaunchParams::default()
    };
    let input = ExecRequest {
        result_file: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        isolation_default: None,
        kind: AgentKind::new_unchecked("claude"),
        action: ExecAction::Launch {
            prompt: Some("fix it".to_owned()),
            extra_args: launch_extra,
        },
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        team_prompt: None,
        machine_teams: false,
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: None,
        tools: None,
        provider_account: ProviderAccountState::Unbound,
        run_id: Some(
            "run_0123456789abcdef0123456789abcdef"
                .parse()
                .expect("run id"),
        ),
        worktree_path: Some(PathBuf::from("/repo/worktree")),
        close_pane_on_exit: true,
        exit_on_run_completion: true,
        subagent: true,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: ExecIdentity {
            row_key: None,
            resume_model_override: false,
            name: Some("swift-otter".to_owned()),
            name_explicit: true,
            launch_id: Some("launch_0123456789abcdef0123456789abcdef".to_owned()),
            params: input_params,
        },
    };

    let actual = parse_exec_request(&input);
    assert_eq!(
        (
            actual.kind.as_str(),
            actual.run_id.as_ref().map(ToString::to_string),
            actual.worktree_path.as_deref(),
            actual.close_pane_on_exit,
            actual.exit_on_run_completion,
        ),
        (
            "claude",
            Some("run_0123456789abcdef0123456789abcdef".to_owned()),
            Some(Path::new("/repo/worktree")),
            true,
            true,
        )
    );
    let ExecAction::Launch { prompt, extra_args } = &actual.action else {
        panic!("expected launch actions");
    };
    assert_eq!(
        (prompt.as_deref(), extra_args.as_slice()),
        (
            Some("fix it"),
            ["--dangerously-skip-permissions".to_owned()].as_slice()
        )
    );
    assert_eq!(
        (
            actual.identity.name.as_deref(),
            actual.identity.name_explicit,
            actual.identity.launch_id.as_deref(),
        ),
        (
            Some("swift-otter"),
            true,
            Some("launch_0123456789abcdef0123456789abcdef"),
        )
    );
    assert_eq!(
        actual.identity.params,
        LaunchParams {
            profile: Some("planner".to_owned()),
            mode: Some(PermissionMode::Yolo),
            role: Some("coder".to_owned()),
            model: Some("opus".to_owned()),
            effort: Some("high".to_owned()),
            budget: Some("$12.50/day".to_owned()),
            team: Some("forge".to_owned()),
            launch_group: Some("launch_group_1".to_owned()),
            launch_ordinal: Some(2),
            lane: Some(design_lane()),
            kind_ordinal: None,
            ..LaunchParams::default()
        }
    );

    let resume_extra = vec!["--verbose".to_owned()];
    let fork_extra = vec!["--branch".to_owned()];
    for input in [
        minimal_exec_request(
            "claude",
            ExecAction::Resume {
                session_id: "sess-1".to_owned(),
                extra_args: resume_extra,
            },
        ),
        minimal_exec_request(
            "codex",
            ExecAction::Fork {
                session_id: "sess-2".to_owned(),
                extra_args: fork_extra,
            },
        ),
    ] {
        let actual = parse_exec_request(&input);
        assert_eq!(actual.kind, input.kind);
        assert_eq!(
            resume_or_fork_contract(&actual.action),
            resume_or_fork_contract(&input.action)
        );
    }

    let mut resume = minimal_exec_request(
        "codex",
        ExecAction::Resume {
            session_id: "sess-resume".to_owned(),
            extra_args: Vec::new(),
        },
    );
    assert_eq!(
        exec_attach_target(&resume),
        Some((
            AgentKind::new_unchecked("codex"),
            AgentSessionId::from("sess-resume"),
        ))
    );
    resume.identity.launch_id = Some("sess-resume".to_owned());
    assert!(
        exec_launch_identity(&resume)
            .expect("resume-only launch identity")
            .is_none(),
        "a resume id stamps the existing session rather than creating a provisional launch"
    );
    for action in [
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
        ExecAction::Fork {
            session_id: "sess-source".to_owned(),
            extra_args: Vec::new(),
        },
    ] {
        assert!(exec_attach_target(&minimal_exec_request("codex", action)).is_none());
    }

    let mut orphan = minimal_exec_request(
        "claude",
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    );
    orphan.identity.launch_id = Some("launch_orphan".to_owned());
    assert_eq!(
        exec_launch_identity(&orphan)
            .expect_err("launch id requires a name")
            .to_string(),
        "--launch-id requires --agent-name"
    );

    for (name, refusal) in [
        ("leader", "@leader"),
        ("-foo", "start it with a letter or a number"),
    ] {
        let mut stored_resume = minimal_exec_request(
            "claude",
            ExecAction::Resume {
                session_id: "sess-legacy".to_owned(),
                extra_args: Vec::new(),
            },
        );
        stored_resume.identity.launch_id = Some("launch_legacy".to_owned());
        stored_resume.identity.name = Some(name.to_owned());
        stored_resume.identity.name_explicit = true;
        let resumed = exec_launch_identity(&stored_resume)
            .expect("resuming a stored agent must succeed")
            .expect("resumed identity");
        assert_eq!(resumed.name, name);

        let mut stored_swap = minimal_exec_request(
            "claude",
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        );
        stored_swap.identity.launch_id = Some("launch_swap".to_owned());
        stored_swap.identity.name = Some(name.to_owned());
        stored_swap.identity.params.epoch = Some(1);
        let swapped = exec_launch_identity(&stored_swap)
            .expect("swapping a stored agent must succeed")
            .expect("swapped identity");
        assert_eq!(swapped.name, name);

        for action in [
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
            ExecAction::Fork {
                session_id: "sess-source".to_owned(),
                extra_args: Vec::new(),
            },
        ] {
            let mut fresh = minimal_exec_request("claude", action);
            fresh.identity.launch_id = Some("launch_fresh".to_owned());
            fresh.identity.name = Some(name.to_owned());
            let err = exec_launch_identity(&fresh)
                .expect_err("a fresh launch or fork must refuse the name")
                .to_string();
            assert!(err.contains(refusal), "{err}");
        }
    }

    for invalid in ["bad name", "-bad name", "rimz"] {
        let mut bad_resume = minimal_exec_request(
            "claude",
            ExecAction::Resume {
                session_id: "sess-bad".to_owned(),
                extra_args: Vec::new(),
            },
        );
        bad_resume.identity.launch_id = Some("launch_bad".to_owned());
        bad_resume.identity.name = Some(invalid.to_owned());
        assert!(
            exec_launch_identity(&bad_resume).is_err(),
            "stored resume still refuses invalid name `{invalid}`"
        );
    }

    let binding = rimz::agents::ProviderAccountBinding::decode(
        r#"{"scope":{"kind":"sub_provider","provider":"alibaba","variant":"international"},"account_key":"owner"}"#,
    )
    .expect("binding");
    for provider_account in [
        ProviderAccountState::Pending {
            binding: binding.clone(),
        },
        ProviderAccountState::Finalized { binding },
    ] {
        let mut request = minimal_exec_request(
            "qwen",
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        );
        request.provider_account = provider_account;
        assert_eq!(parse_exec_request(&request), request);
    }
}

mod pane_exec {
    use super::*;

    #[test]
    fn hold_requires_a_kept_subagent_with_a_live_watch_or_a_stopped_kept_run() {
        for bits in 0..128 {
            let subagent = bits & 1 != 0;
            let keep = bits & 2 != 0;
            let live_watch = bits & 4 != 0;
            let parent_ended = bits & 8 != 0;
            let cleanup = bits & 16 != 0;
            let interrupted = bits & 32 != 0;
            let run_stopped = bits & 64 != 0;
            assert_eq!(
                should_hold_kept_pane(
                    subagent,
                    keep,
                    live_watch,
                    parent_ended,
                    run_stopped,
                    cleanup,
                    interrupted
                ),
                matches!(bits, 7 | 71 | 66 | 70),
                "subagent={subagent} keep={keep} watch={live_watch} parent_ended={parent_ended} run_stopped={run_stopped} cleanup={cleanup} interrupted={interrupted}"
            );
        }
    }

    #[test]
    fn exit_hint_policy_covers_every_interactive_wrapper() {
        let mut run_owned = bare_exec_args();
        run_owned.run_id = Some(rimz::RunId::new());
        let mut worktree_owned = bare_exec_args();
        worktree_owned.worktree_path = Some(PathBuf::from("/tmp/rimz-worktree"));
        let mut empty_dir_owned = worktree_owned.clone();
        empty_dir_owned.identity.params.checkout = Some("/repo".into());
        let mut completion_owned = bare_exec_args();
        completion_owned.run_id = Some(rimz::RunId::new());
        completion_owned.exit_on_run_completion = true;
        completion_owned.close_pane_on_exit = true;
        let mut subagent_completion_owned = completion_owned.clone();
        subagent_completion_owned.subagent = true;
        let mut close_owned = bare_exec_args();
        close_owned.close_pane_on_exit = true;
        let mut child_without_run = close_owned.clone();
        child_without_run.subagent = true;

        for (name, args, hint, record_end, drop_to_shell) in [
            ("bare", bare_exec_args(), true, true, false),
            ("supervised run", run_owned, false, true, false),
            ("worktree", worktree_owned, true, true, true),
            ("empty-dir", empty_dir_owned, true, true, false),
            ("completion", completion_owned, false, false, false),
            (
                "subagent completion",
                subagent_completion_owned,
                false,
                true,
                false,
            ),
            ("close", close_owned, true, true, true),
            ("child without run", child_without_run, true, true, false),
        ] {
            assert_eq!(should_print_exit_hint(&args, false), hint, "{name}");
            assert!(!should_print_exit_hint(&args, true), "{name}");
            assert_eq!(should_record_end_trace(&args), record_end, "{name}");
            assert_eq!(should_drop_to_shell(&args, false), drop_to_shell, "{name}");
            assert!(!should_drop_to_shell(&args, true), "{name}");
        }

        for action in [
            bare_exec_args().action,
            ExecAction::Resume {
                session_id: "sess-source".to_owned(),
                extra_args: Vec::new(),
            },
            ExecAction::Fork {
                session_id: "sess-source".to_owned(),
                extra_args: Vec::new(),
            },
        ] {
            let mut args = bare_exec_args();
            args.action = action;
            assert!(should_print_exit_hint(&args, false));
        }
    }

    #[test]
    fn abrupt_exit_of_an_agent_parked_for_recovery_is_not_deliberate() {
        for (abrupt, listed, pending, expected, expected_reads) in [
            (false, false, false, true, &[][..]),
            (false, true, true, true, &[]),
            (true, false, false, false, &["listing"]),
            (true, false, true, false, &["listing"]),
            (true, true, false, true, &["listing", "pending"]),
            (true, true, true, false, &["listing", "pending"]),
        ] {
            let reads = RefCell::new(Vec::new());
            let deliberate = close_is_deliberate(
                abrupt,
                || {
                    reads.borrow_mut().push("listing");
                    listed
                },
                || {
                    reads.borrow_mut().push("pending");
                    pending
                },
            );
            let case = format!("abrupt={abrupt} listed={listed} pending={pending}");
            assert_eq!(deliberate, expected, "{case}");
            assert_eq!(reads.into_inner(), expected_reads, "{case}");
        }
    }

    /// The respawn decision is the consumer's: whatever ended the relaunch
    /// during the wait (a late first hook, a terminal or timed-out run, an
    /// ended parent, a stop) is read by the last ask before the spawn.
    /// A rebirth parks the agent after its wrapper took the pane; the wrapper's
    /// abrupt exit then reads the record through a real store and stamps nothing.
    #[test]
    fn wrapper_of_an_agent_parked_after_its_attach_stamps_no_end() {
        const CHILD: &str = "RIMZ_TEST_PARKED_WRAPPER";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args([
                    "--exact",
                    concat!(
                        module_path!(),
                        "::wrapper_of_an_agent_parked_after_its_attach_stamps_no_end"
                    )
                    .split_once("::")
                    .expect("test module has a crate prefix")
                    .1,
                    "--nocapture",
                ])
                .env_remove("ZELLIJ_PANE_ID")
                .env("TMUX_PANE", "%7")
                .env(CHILD, "1")
                .output()
                .expect("run with the wrapper's pane");
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = test_workspace(dir.path());
        let store = rimz::Store::open(
            rimz::StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("paths"),
            rimz::RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime"),
        )
        .expect("store");
        let kind = AgentKind::new_unchecked("claude");
        let session = AgentSessionId::from("alpha");
        store
            .attach_agent_pane(
                &kind,
                &session,
                None,
                &rimz::ids::LoginName::default(),
                &workspace.session_name,
                &rimz::ids::PaneId::from_parts(MuxName::Tmux, "%7"),
                rimz::pane::RuntimeOwner::new(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    "alpha",
                    std::process::id(),
                    None,
                ),
                None,
                None,
                None,
            )
            .expect("the wrapper's attach");
        let park = |agents: serde_json::Value| {
            let record = &store.paths().pending_recovery;
            std::fs::create_dir_all(record.parent().expect("records dir")).expect("records dir");
            std::fs::write(
                record,
                serde_json::json!({"version": 1, "agents": agents}).to_string(),
            )
            .expect("write pending record");
        };
        let invocation = ExecInvocationContext {
            workspace: &workspace,
            cwd: dir.path().to_owned(),
            store: RefCell::new(Some(store.clone())),
            effective_isolation: None,
        };
        let request = minimal_exec_request(
            "claude",
            ExecAction::Resume {
                session_id: "alpha".to_owned(),
                extra_args: Vec::new(),
            },
        );
        let ends = || {
            store
                .read_events()
                .expect("read events")
                .iter()
                .filter(|event| {
                    matches!(
                        event.kind(),
                        rimz::store::event::EventKind::AgentLifecycle(payload)
                            if payload.event_name.as_deref() == Some(AGENT_ENDED_EVENT)
                    )
                })
                .count()
        };

        park(serde_json::json!([["claude", "alpha"]]));
        let parked = stamp_own_end_if_deliberate(&invocation, &request, true, || true, |_| {});
        assert_eq!(
            parked,
            (false, None),
            "a parked agent's close is not deliberate"
        );
        assert_eq!(ends(), 0, "no end stamp for a parked agent");

        park(serde_json::json!([]));
        let closed = stamp_own_end_if_deliberate(&invocation, &request, true, || true, |_| {});
        assert_eq!(
            closed,
            (
                true,
                Some(EndedSession {
                    kind,
                    agent_id: session,
                    name: None,
                    is_child_session: false,
                })
            ),
            "a pane close ends"
        );
        assert_eq!(ends(), 1);
    }

    #[test]
    fn exit_hints_use_best_relaunch_identity() {
        let mut team = bare_exec_args();
        team.identity.params.team = Some("trim".to_owned());
        team.identity.params.role = Some("pruner".to_owned());
        team.identity.params.profile = Some("codex-plan".to_owned());
        let mut profile = bare_exec_args();
        profile.identity.params.profile = Some("codex-plan".to_owned());
        assert_eq!(relaunch_command(&team), "rimz agents trim.pruner");
        assert_eq!(relaunch_command(&profile), "rimz agents codex-plan");
        assert_eq!(relaunch_command(&bare_exec_args()), "rimz agents codex");

        let status = exit_status(0);
        let message = exit_hint(&profile, None, &status, false, false, None, None);
        assert_eq!(
            message,
            format!(
                "rimz: agent `codex` exited ({status}); relaunch with `rimz agents codex-plan`\r\n"
            )
        );
    }

    #[test]
    fn exit_hint_names_the_workflow_of_an_embedded_profile_instead_of_a_command() {
        let mut request = bare_exec_args();
        request.identity.params.profile = Some("land~triager".to_owned());
        let status = exit_status(0);
        let advice = "profile `triager` launches only from workflow `land`";
        assert_eq!(
            exit_hint(&request, None, &status, false, false, None, None),
            format!("rimz: agent `codex` exited ({status}); {advice}\r\n")
        );
        assert_eq!(
            exit_hint(&request, None, &status, true, false, None, None),
            format!("rimz: agent `codex` failed to start ({status}); {advice}\r\n")
        );
    }

    #[test]
    fn exit_hint_teaches_resume_for_a_redeemable_session() {
        let mut request = bare_exec_args();
        request.identity.name = Some("bright-otter".into());
        request.identity.params.team = Some("forge".into());
        request.identity.params.role = Some("coder".into());
        let status = exit_status(0);
        let message = exit_hint(&request, None, &status, false, true, None, None);
        assert_eq!(
            message,
            format!(
                "rimz: agent `codex` exited ({status}); resume with `rimz agents resume \
                 @bright-otter`, or start fresh with `rimz agents forge.coder`\r\n"
            )
        );

        // A startup failure never advertises resume: there is no conversation.
        let failed = exit_status(1);
        let message = exit_hint(&request, None, &failed, true, true, None, None);
        assert_eq!(
            message,
            format!(
                "rimz: agent `codex` failed to start ({failed}); relaunch with `rimz agents forge.coder`\r\n"
            )
        );

        // A refused fresh launch left no conversation; a refused resume left
        // its conversation intact, so its hint resumes it.
        let refused = exit_status(rimz::agents::capabilities::SESSION_STEP_REFUSED);
        let mut solo = bare_exec_args();
        solo.identity.name = Some("plain-fig".into());
        for startup_failure in [false, true] {
            for (request, resumable, rerun) in [
                (&request, false, "relaunch with `rimz agents forge.coder`"),
                (
                    &request,
                    true,
                    "fix it, then resume with `rimz agents resume @bright-otter`, or start \
                     fresh with `rimz agents forge.coder`",
                ),
                (&solo, false, "relaunch with `rimz agents codex`"),
                (
                    &solo,
                    true,
                    "fix it, then resume with `rimz agents resume @plain-fig`",
                ),
            ] {
                assert_eq!(
                    exit_hint(
                        request,
                        None,
                        &refused,
                        startup_failure,
                        resumable,
                        None,
                        None,
                    ),
                    format!(
                        "rimz: agent `codex` launch was refused; see the reason above; {rerun}\r\n"
                    )
                );
            }
        }
    }

    #[test]
    fn team_seat_exit_hint_prints_resume_and_fresh_with_worktree_and_quoting() {
        let mut request = bare_exec_args();
        request.identity.name = Some("bright-otter".into());
        request.identity.params.team = Some("forge".into());
        request.identity.params.role = Some("coder".into());
        let ok = exit_status(0);
        let failed = exit_status(1);
        let refused = exit_status(rimz::agents::capabilities::SESSION_STEP_REFUSED);

        let cases = [
            (
                "resumable worktree exit",
                exit_hint(&request, Some("feat-a"), &ok, false, true, None, None),
                format!(
                    "rimz: agent `codex` exited ({ok}); resume with `rimz agents forge.coder \
                     --continue -w feat-a`, or start fresh with `rimz agents forge.coder -w \
                     feat-a --existing`\r\n"
                ),
            ),
            (
                "non-resumable worktree exit",
                exit_hint(&request, Some("feat-a"), &ok, false, false, None, None),
                format!(
                    "rimz: agent `codex` exited ({ok}); relaunch with `rimz agents forge.coder \
                     -w feat-a --existing`\r\n"
                ),
            ),
            (
                "worktree startup failure",
                exit_hint(&request, Some("feat-a"), &failed, true, true, None, None),
                format!(
                    "rimz: agent `codex` failed to start ({failed}); relaunch with `rimz agents \
                     forge.coder -w feat-a --existing`\r\n"
                ),
            ),
            (
                "refused resumable worktree",
                exit_hint(&request, Some("feat-a"), &refused, false, true, None, None),
                "rimz: agent `codex` launch was refused; see the reason above; fix it, then \
                 resume with `rimz agents forge.coder --continue -w feat-a`, or start fresh with \
                 `rimz agents forge.coder -w feat-a --existing`\r\n"
                    .to_owned(),
            ),
            (
                "refused non-resumable worktree",
                exit_hint(&request, Some("feat-a"), &refused, false, false, None, None),
                "rimz: agent `codex` launch was refused; see the reason above; relaunch with \
                 `rimz agents forge.coder -w feat-a --existing`\r\n"
                    .to_owned(),
            ),
            (
                "shell-quoted worktree name",
                exit_hint(&request, Some("feat a"), &ok, false, true, None, None),
                format!(
                    "rimz: agent `codex` exited ({ok}); resume with `rimz agents forge.coder \
                     --continue -w 'feat a'`, or start fresh with `rimz agents forge.coder -w \
                     'feat a' --existing`\r\n"
                ),
            ),
        ];
        let got: Vec<_> = cases
            .iter()
            .map(|(label, got, _)| (*label, got.as_str()))
            .collect();
        let expected: Vec<_> = cases
            .iter()
            .map(|(label, _, expected)| (*label, expected.as_str()))
            .collect();
        assert_eq!(got, expected);

        // Non-team seats keep their existing shape even when a worktree name is passed.
        let mut solo = bare_exec_args();
        solo.identity.name = Some("plain-fig".into());
        assert_eq!(
            exit_hint(&solo, Some("feat-a"), &ok, false, true, None, None),
            format!(
                "rimz: agent `codex` exited ({ok}); resume with `rimz agents resume @plain-fig`\r\n"
            )
        );
    }

    #[test]
    fn exit_hint_worktree_name_matches_managed_worktree_only() {
        let workspace = test_workspace(Path::new("/code/repo"));
        let config = rimz::config::WorktreeConfig::default();

        let with_lane = |json: serde_json::Value| {
            let mut req = bare_exec_args();
            req.identity.params.lane = Some(serde_json::from_value(json).expect("lane"));
            req
        };
        let managed = with_lane(serde_json::json!({
            "home": "worktree",
            "path": "/code/repo-worktrees/feat-a",
        }));
        let named_at_worktree = with_lane(serde_json::json!({
            "home": "worktree",
            "path": "/code/repo-worktrees/feat-a",
            "name": "review",
        }));
        let root_channel = with_lane(serde_json::json!({
            "home": "trunk",
            "path": "/code/repo",
            "name": "forge",
        }));
        let foreign_cwd = with_lane(serde_json::json!({
            "home": "foreign",
            "path": "/tmp/elsewhere/feat-a",
        }));
        let mut legacy_wt = bare_exec_args();
        legacy_wt.worktree_path = Some(PathBuf::from("/code/repo-worktrees/legacy-b"));
        let bare = bare_exec_args();

        let cases = [
            (
                "managed worktree",
                exit_hint_worktree_name(&workspace, &config, &managed),
                Some("feat-a"),
            ),
            (
                "named lane at managed worktree",
                exit_hint_worktree_name(&workspace, &config, &named_at_worktree),
                None,
            ),
            (
                "project root channel",
                exit_hint_worktree_name(&workspace, &config, &root_channel),
                None,
            ),
            (
                "foreign --cwd",
                exit_hint_worktree_name(&workspace, &config, &foreign_cwd),
                None,
            ),
            (
                "legacy worktree_path fallback",
                exit_hint_worktree_name(&workspace, &config, &legacy_wt),
                Some("legacy-b"),
            ),
            (
                "no path recorded",
                exit_hint_worktree_name(&workspace, &config, &bare),
                None,
            ),
        ];
        let got: Vec<_> = cases.iter().map(|(label, got, _)| (*label, *got)).collect();
        let expected: Vec<_> = cases
            .iter()
            .map(|(label, _, expected)| (*label, *expected))
            .collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn solo_exit_hint_prefers_stamped_name_then_request_then_session() {
        let mut request = bare_exec_args();
        request.identity.name = Some("requested-pet".into());
        let session = AgentSessionId::from("019f796b-f60b-7ab0-9adb-35be6e6904b7");
        let status = exit_status(0);
        for (stamped, requested, expected) in [
            (Some("folded-pet"), Some("requested-pet"), "folded-pet"),
            (None, Some("requested-pet"), "requested-pet"),
            (None, None, session.as_str()),
        ] {
            request.identity.name = requested.map(str::to_owned);
            assert_eq!(
                exit_hint(
                    &request,
                    None,
                    &status,
                    false,
                    true,
                    stamped,
                    Some(&session)
                ),
                format!(
                    "rimz: agent `codex` exited ({status}); resume with `rimz agents resume @{expected}`\r\n"
                )
            );
        }
    }

    #[test]
    fn exit_hint_stays_one_line_in_a_worktree() {
        let path = Path::new("/code/query-engine-worktrees/feat-a");
        let mut request = bare_exec_args();
        request.identity.params.profile = Some("codex-plan".into());
        request.identity.name = Some("bright-otter".into());
        request.worktree_path = Some(path.to_owned());
        for (startup_failure, resumable, code, action) in [
            (false, false, 0, "exited"),
            (false, true, 0, "exited"),
            (true, true, 1, "failed to start"),
        ] {
            let status = exit_status(code);
            let command = if resumable && !startup_failure {
                "resume with `rimz agents resume @bright-otter`"
            } else {
                "relaunch with `rimz agents codex-plan`"
            };
            assert_eq!(
                exit_hint(
                    &request,
                    Some("feat-a"),
                    &status,
                    startup_failure,
                    resumable,
                    None,
                    None,
                ),
                format!("rimz: agent `codex` {action} ({status}); {command}\r\n")
            );
        }
    }

    #[test]
    fn exit_hints_offer_session_resume_for_peers_not_children() {
        let session = "019f796b-f60b-7ab0-9adb-35be6e6904b7";
        let own = rimz::ids::PaneId::parse(OWN_PANE).unwrap();
        let status = exit_status(0);
        for launch in [Some("launch_a"), None] {
            let request = exit_request(launch, Some(session));
            for (parent, depth) in [
                (None, Some(3)),
                (Some("parent"), Some(1)),
                (Some("parent"), None),
            ] {
                let mut agent = pane_row(session, launch, OWN_PANE, 10, true);
                agent.name = Some("swift-otter".into());
                agent.parent_agent_id = parent.map(AgentSessionId::from);
                agent.launch_depth = depth;
                let ended = exit_end_target(&[agent], Some(&own), &request).unwrap();
                let resumable = exited_session_resumable(Some(&ended));
                let hint = exit_hint(
                    &request,
                    None,
                    &status,
                    false,
                    resumable,
                    ended.name.as_deref(),
                    Some(&ended.agent_id),
                );
                let command = if parent.is_none() {
                    "resume with `rimz agents resume @swift-otter`"
                } else {
                    "relaunch with `rimz agents codex`"
                };
                assert_eq!(
                    hint,
                    format!("rimz: agent `codex` exited ({status}); {command}\r\n")
                );
            }
        }
    }

    #[test]
    fn exited_session_resumable_requires_real_id_and_resume_cli() {
        let codex = EndedSession {
            kind: rimz::ids::AgentKind::new_unchecked("codex"),
            agent_id: rimz::ids::AgentSessionId::from("019f796b-f60b-7ab0-9adb-35be6e6904b7"),
            name: None,
            is_child_session: false,
        };
        assert!(exited_session_resumable(Some(&codex)));

        let provisional = EndedSession {
            kind: rimz::ids::AgentKind::new_unchecked("codex"),
            agent_id: rimz::ids::AgentSessionId::from("launch_019f2cecea067320b667c5946d266e64"),
            name: None,
            is_child_session: false,
        };
        assert!(!exited_session_resumable(Some(&provisional)));
        assert!(!exited_session_resumable(None));
    }

    fn exit_status(code: i32) -> std::process::ExitStatus {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;

            std::process::ExitStatus::from_raw(code << 8)
        }
        #[cfg(windows)]
        {
            std::process::Command::new("cmd")
                .args(["/C", &format!("exit {code}")])
                .status()
                .expect("exit status")
        }
    }
}

mod runs {
    use super::*;

    #[test]
    fn session_provider_exit_settles_without_waiting_for_terminal_hooks() {
        let state = tempfile::tempdir().unwrap();
        let runtime = tempfile::Builder::new()
            .prefix("rr")
            .tempdir_in("/tmp")
            .unwrap();
        let workspace = test_workspace(state.path());
        let paths = rimz::StatePaths::under(workspace.workspace_id.clone(), state.path()).unwrap();
        let runtime =
            rimz::RuntimePaths::under(workspace.workspace_id.clone(), runtime.path()).unwrap();
        let store = rimz::Store::open(paths, runtime).unwrap();
        let mut record = RunRecord::new(
            workspace.workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            PermissionMode::Auto,
            "go".into(),
            state.path().to_owned(),
        );
        record.lifecycle = rimz::store::run::RunLifecycle::Session;
        let context = RunExecContext {
            run_id: record.run_id.clone(),
            store,
            session_name: workspace.session_name.clone(),
            workspace,
        };
        let globals = GlobalFlags {
            mux: Some(MuxName::Tmux),
            tmux: false,
            zellij: false,
            root: None,
            color: crate::cli::ColorWhen::Auto,
        };
        // Only the clock tells the grace path from the session path for a
        // `Pending` record: both settle it `Failed`. The first call pays the
        // process's cold page faults and lazy loads (the embedded price book,
        // the agent registry), about 0.1 s idle and over 1 s on a starved
        // host, so the grace sits far above that cost: a call that enters
        // the grace wait sleeps it out in full.
        let grace = Duration::from_secs(30);
        let mut outcomes = Vec::new();
        for status in [RunStatus::Pending, RunStatus::Running, RunStatus::Canceled] {
            record.status = status;
            rimz::harness::run::create(context.store.paths(), &record).unwrap();
            let start = Instant::now();
            fail_run_if_child_exited_first(&context, &globals, grace, None, None);
            let stored = rimz::harness::run::load(context.store.paths(), &record.run_id).unwrap();
            outcomes.push((stored.status, start.elapsed() < grace));
        }
        assert_eq!(
            outcomes,
            [
                (RunStatus::Failed, true),
                (RunStatus::Completed, true),
                (RunStatus::Canceled, true)
            ]
        );
    }

    #[test]
    fn child_exit_drains_an_already_appended_stop_before_failing_the_run() {
        queued_stop_at_child_exit(false);
    }

    #[test]
    fn child_exit_waits_for_a_resident_drain_beyond_the_terminal_hook_grace() {
        queued_stop_at_child_exit(true);
    }

    fn queued_stop_at_child_exit(slow_resident: bool) {
        let state = tempfile::tempdir().unwrap();
        let root = state.path().canonicalize().unwrap();
        let workspace_id = WorkspaceId::from_project_root(&root);
        let paths = rimz::StatePaths::under(workspace_id.clone(), state.path()).unwrap();
        let runtime_root = tempfile::Builder::new()
            .prefix("rr")
            .tempdir_in("/tmp")
            .unwrap();
        let runtime = rimz::RuntimePaths::under(workspace_id.clone(), runtime_root.path()).unwrap();
        let store = rimz::Store::open(paths, runtime).unwrap();
        let mut workspace = test_workspace(&root);
        workspace.workspace_id = workspace_id.clone();
        workspace.project_root = root.clone();
        workspace.worktree_root = root.clone();
        store.record_workspace(&workspace).unwrap();
        let mut run = RunRecord::new(
            workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            PermissionMode::Auto,
            "task".into(),
            root.clone(),
        );
        run.status = RunStatus::Running;
        run.agent_id = Some("exit-stop".into());
        rimz::harness::run::create(store.paths(), &run).unwrap();
        let frame = rimz::store::ingress::HookIngress {
            soft_compact_claim: None,
            boot_id: None,
            schema_version: "1".into(),
            event_id: rimz::EventId::new(),
            ts: jiff::Timestamp::now(),
            source: AgentKind::new_unchecked("claude"),
            event: Some("Stop".into()),
            payload:
                serde_json::json!({"session_id": "exit-stop", "last_assistant_message": "done"})
                    .to_string(),
            cwd: root.clone(),
            hook_pid: std::process::id(),
            env: std::collections::BTreeMap::from([
                ("RIMZ_RUN_ID".into(), run.run_id.to_string()),
                ("RIMZ_PROJECT_ROOT".into(), root.display().to_string()),
                ("RIMZ_WORKSPACE_ID".into(), workspace_id.to_string()),
                ("RIMZ_AGENT_PID".into(), std::process::id().to_string()),
            ]),
        };
        {
            let lock =
                rimz::disk::lock::SharedAppendLock::acquire(&store.paths().hook_ingress_lock)
                    .unwrap();
            rimz::store::ingress::append(store.paths(), &frame, &lock).unwrap();
        }
        let context = RunExecContext {
            run_id: run.run_id.clone(),
            store,
            session_name: workspace.session_name.clone(),
            workspace,
        };
        let globals = GlobalFlags {
            mux: None,
            zellij: false,
            tmux: false,
            root: None,
            color: crate::cli::ColorWhen::Never,
        };
        std::thread::scope(|scope| {
            if slow_resident {
                let lifetime = rimz::disk::lock::WorkspaceLock::acquire(
                    &context.store.runtime_paths().hook_drainer_lock(),
                )
                .unwrap();
                let listener = std::os::unix::net::UnixListener::bind(
                    context.store.runtime_paths().hook_drainer_socket_path(),
                )
                .unwrap();
                let store = &context.store;
                scope.spawn(move || {
                    use std::io::{BufRead, Write};
                    let _lifetime = lifetime;
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = String::new();
                    std::io::BufReader::new(&stream)
                        .read_line(&mut request)
                        .unwrap();
                    let request: serde_json::Value = serde_json::from_str(&request).unwrap();
                    assert_eq!(request["through"], 0);
                    std::thread::sleep(RUN_EXIT_TERMINAL_GRACE * 2 + Duration::from_millis(200));
                    run.status = RunStatus::Completed;
                    run.last_message = Some("done".into());
                    rimz::harness::run::create(store.paths(), &run).unwrap();
                    let _ = stream.write_all(b"{\"applied\":0,\"reply\":null}\n");
                });
            }
            rimz::hook_drain::testkit::with_in_process_apply(|| {
                fail_run_if_child_exited_first(
                    &context,
                    &globals,
                    RUN_EXIT_TERMINAL_GRACE,
                    None,
                    None,
                );
            });
            let completed =
                rimz::harness::run::load(context.store.paths(), &context.run_id).unwrap();
            assert_eq!(
                completed.status,
                RunStatus::Completed,
                "the terminal decision must see the queued Stop"
            );
            assert_eq!(completed.last_message.as_deref(), Some("done"));
        });
    }

    #[tokio::test(flavor = "current_thread")]
    async fn child_exit_marks_nonterminal_run_failed_and_wakes_waiter() {
        #[cfg(unix)]
        if std::env::var_os("RIMZ_TEST_EXIT_CAPTURE_LOG").is_none() {
            use std::os::unix::fs::PermissionsExt;

            let bin = tempfile::tempdir().expect("fake mux dir");
            let tmux = bin.path().join("tmux");
            std::fs::write(
                &tmux,
                "#!/bin/sh\n[ \"$1\" = '-S' ] || exit 1\nshift 3\n[ \"$*\" = 'capture-pane -p -t %7 -S -60' ] || exit 1\nprintf 'capture\\n' >> \"$RIMZ_TEST_EXIT_CAPTURE_LOG\"\nprintf 'provider failure evidence\\n'\n",
            )
            .expect("fake tmux");
            std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755))
                .expect("executable tmux");
            let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args([
                    "--exact",
                    concat!(
                        module_path!(),
                        "::child_exit_marks_nonterminal_run_failed_and_wakes_waiter"
                    )
                    .split_once("::")
                    .expect("test module has a crate prefix")
                    .1,
                    "--nocapture",
                ])
                .env("PATH", bin.path())
                .env("XDG_RUNTIME_DIR", bin.path())
                .env("TMUX_PANE", "%7")
                .env("RIMZ_TEST_EXIT_CAPTURE_LOG", bin.path().join("captures"))
                .output()
                .expect("isolated capture test");
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                std::fs::read_to_string(bin.path().join("captures")).expect("capture log"),
                "capture\ncapture\ncapture\ncapture\ncapture\ncapture\n"
            );
            return;
        }

        let state = tempfile::tempdir().expect("state dir");
        let runtime_root = tempfile::Builder::new()
            .prefix("rr")
            .tempdir_in("/tmp")
            .expect("runtime dir");
        let workspace_id = WorkspaceId::from_project_root(Path::new("/tmp/rimz-run"));
        let paths = rimz::StatePaths::under(workspace_id.clone(), state.path()).expect("paths");
        let runtime =
            rimz::RuntimePaths::under(workspace_id.clone(), runtime_root.path()).expect("runtime");
        paths.ensure_dirs().expect("state dirs");
        runtime.ensure_dirs().expect("runtime dirs");
        let record = RunRecord::new(
            workspace_id.clone(),
            AgentKind::new_unchecked("codex"),
            PermissionMode::Auto,
            "summarize".to_owned(),
            Path::new("/tmp/rimz-run").to_path_buf(),
        );
        let run_id = record.run_id.clone();
        rimz::harness::run::create(&paths, &record).expect("create run");
        let context = RunExecContext {
            run_id: run_id.clone(),
            store: rimz::Store::open(paths.clone(), runtime).expect("store"),
            session_name: "rimz-test".to_owned(),
            workspace: rimz::ResolvedWorkspace {
                workspace_id: workspace_id.clone(),
                project_root: Path::new("/tmp/rimz-run").to_path_buf(),
                cwd_project_root: None,
                root_class: rimz::workspace::RootClass::Directory,
                worktree_root: Path::new("/tmp/rimz-run").to_path_buf(),
                worktree_branch: None,
                session_name: "rimz-test".to_owned(),
                mux_hint: None,
            },
        };
        let waiter = rimz::harness::run_wake::RunWaiter::bind(
            context.store.runtime_paths(),
            ExpectedRunFrame {
                workspace_id,
                run_id: run_id.clone(),
            },
            rimz::harness::run::RunCancellation::new(),
        )
        .expect("bind run");

        let globals = GlobalFlags {
            mux: Some(MuxName::Tmux),
            zellij: false,
            tmux: false,
            root: None,
            color: crate::cli::ColorWhen::Auto,
        };

        fail_run_if_child_exited_first(&context, &globals, Duration::ZERO, None, None);

        let failed = rimz::harness::run::load(&paths, &run_id).expect("load failed run");
        assert_eq!(failed.status, RunStatus::Failed);
        let terminal = waiter
            .wait_terminal(&context.store, Some(Duration::from_secs(1)), None)
            .await
            .expect("run wait");
        assert_eq!(terminal.status, RunStatus::Failed);
        #[cfg(unix)]
        {
            assert_eq!(
                terminal.failure_tail.as_deref(),
                Some("provider failure evidence")
            );
            for status in [
                RunStatus::Failed,
                RunStatus::VerifyFailed,
                RunStatus::TimedOut,
                RunStatus::BudgetExceeded,
                RunStatus::Canceled,
                RunStatus::Completed,
            ] {
                let mut record = terminal.clone();
                record.status = status;
                record.failure_tail = None;
                rimz::harness::run::create(&paths, &record).expect("terminal run without evidence");
                assert!(
                    rimz::store::run::run_waiter_is_live(context.store.runtime_paths(), &run_id)
                        .expect("probe waiter")
                );

                fail_run_if_child_exited_first(&context, &globals, Duration::ZERO, None, None);

                let captured = rimz::harness::run::load(&paths, &run_id).expect("captured run");
                assert_eq!(captured.status, status);
                assert_eq!(
                    captured.failure_tail.as_deref(),
                    (status != RunStatus::Completed).then_some("provider failure evidence")
                );
                fail_run_if_child_exited_first(&context, &globals, Duration::ZERO, None, None);
            }
        }
    }

    #[test]
    fn an_exit_from_the_handed_over_pane_leaves_the_run_to_its_replacement() {
        let state = tempfile::tempdir().expect("state dir");
        let runtime_root = tempfile::Builder::new()
            .prefix("rr")
            .tempdir_in("/tmp")
            .expect("runtime dir");
        let workspace_id = WorkspaceId::from_project_root(Path::new("/tmp/rimz-run"));
        let paths = rimz::StatePaths::under(workspace_id.clone(), state.path()).expect("paths");
        let runtime =
            rimz::RuntimePaths::under(workspace_id.clone(), runtime_root.path()).expect("runtime");
        paths.ensure_dirs().expect("state dirs");
        runtime.ensure_dirs().expect("runtime dirs");
        let old = rimz::ids::PaneId::parse("tmux:%7").expect("pane");
        let mut record = RunRecord::new(
            workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            PermissionMode::Auto,
            "summarize".to_owned(),
            Path::new("/tmp/rimz-run").to_path_buf(),
        );
        record.handed_over_from = Some(old.clone());
        rimz::harness::run::create(&paths, &record).expect("create run");
        let context = RunExecContext {
            run_id: record.run_id.clone(),
            store: rimz::Store::open(paths.clone(), runtime).expect("store"),
            session_name: "rimz-test".to_owned(),
            workspace: rimz::ResolvedWorkspace {
                workspace_id,
                project_root: Path::new("/tmp/rimz-run").to_path_buf(),
                cwd_project_root: None,
                root_class: rimz::workspace::RootClass::Directory,
                worktree_root: Path::new("/tmp/rimz-run").to_path_buf(),
                worktree_branch: None,
                session_name: "rimz-test".to_owned(),
                mux_hint: None,
            },
        };
        let globals = GlobalFlags {
            mux: None,
            zellij: false,
            tmux: false,
            root: None,
            color: crate::cli::ColorWhen::Never,
        };
        let reported = std::cell::Cell::new(false);

        settle_exited_run(&context, &globals, Duration::ZERO, Some(&old), None, || {
            reported.set(true);
            true
        });

        let kept = rimz::harness::run::load(&paths, &record.run_id).expect("load run");
        assert_eq!(kept.status, record.status, "the replacement owns the run");
        assert!(!reported.get(), "the superseded wrapper reports nothing");

        // A restart that stamps the run after the wrapper's first read: the locked
        // failure write, after the drain and the grace wait, still leaves it.
        fail_run_if_child_exited_first(&context, &globals, Duration::ZERO, Some(&old), None);
        let kept = rimz::harness::run::load(&paths, &record.run_id).expect("load run");
        assert_eq!(kept.status, record.status, "the late fail write is refused");
        assert_eq!(kept.failure_tail, None, "no tail is captured onto it");

        let replacement = rimz::ids::PaneId::parse("tmux:%9").expect("pane");
        settle_exited_run(
            &context,
            &globals,
            Duration::ZERO,
            Some(&replacement),
            None,
            || {
                reported.set(true);
                true
            },
        );

        let settled = rimz::harness::run::load(&paths, &record.run_id).expect("load run");
        assert_eq!(
            settled.status,
            RunStatus::Failed,
            "any other pane's exit settles it"
        );
        assert!(reported.get());
    }

    #[cfg(unix)]
    #[test]
    fn refused_step_exit_wakes_waiter_and_workflow_without_pane_capture() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixDatagram;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tracing_subscriber::prelude::*;

        if std::env::var_os("RIMZ_TEST_REFUSED_WAKE_LOG").is_none() {
            let bin = tempfile::tempdir().expect("fake mux dir");
            let tmux = bin.path().join("tmux");
            std::fs::write(
                &tmux,
                "#!/bin/sh\nprintf 'capture\\n' >> \"$RIMZ_TEST_REFUSED_WAKE_LOG\"\nexit 1\n",
            )
            .expect("fake tmux");
            std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755))
                .expect("executable tmux");
            let log = bin.path().join("captures");
            let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args([
                    "--exact",
                    concat!(
                        module_path!(),
                        "::refused_step_exit_wakes_waiter_and_workflow_without_pane_capture"
                    )
                    .split_once("::")
                    .expect("test module has a crate prefix")
                    .1,
                    "--nocapture",
                ])
                .env("PATH", bin.path())
                .env("XDG_RUNTIME_DIR", bin.path())
                .env("TMUX_PANE", "%7")
                .env("RIMZ_TEST_REFUSED_WAKE_LOG", &log)
                .output()
                .expect("isolated refused-wake test");
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                !log.exists(),
                "a refused step's settled run must trigger no pane capture: {:?}",
                std::fs::read_to_string(&log)
            );
            return;
        }

        struct CountWorkflowWakes(Arc<AtomicUsize>);

        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CountWorkflowWakes {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _context: tracing_subscriber::layer::Context<'_, S>,
            ) {
                event.record(
                    &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                        if field.name() == "message"
                            && format!("{value:?}").contains("could not wake the workflow run")
                        {
                            self.0.fetch_add(1, Ordering::SeqCst);
                        }
                    },
                );
            }
        }

        let own_pane = rimz::ids::PaneId::parse("tmux:%7").expect("pane");
        let globals = GlobalFlags {
            mux: Some(MuxName::Tmux),
            zellij: false,
            tmux: false,
            root: None,
            color: crate::cli::ColorWhen::Never,
        };
        let mut results = Vec::new();
        for (label, lifecycle, exit_code, superseded_pane) in [
            (
                "turn_refused",
                rimz::store::run::RunLifecycle::Turn,
                Some(rimz::agents::capabilities::SESSION_STEP_REFUSED),
                false,
            ),
            (
                "session_refused",
                rimz::store::run::RunLifecycle::Session,
                Some(rimz::agents::capabilities::SESSION_STEP_REFUSED),
                false,
            ),
            (
                "turn_signaled",
                rimz::store::run::RunLifecycle::Turn,
                None,
                false,
            ),
            (
                "session_signaled",
                rimz::store::run::RunLifecycle::Session,
                None,
                false,
            ),
            (
                "turn_other_exit",
                rimz::store::run::RunLifecycle::Turn,
                Some(1),
                false,
            ),
            (
                "session_other_exit",
                rimz::store::run::RunLifecycle::Session,
                Some(1),
                false,
            ),
            (
                "turn_refused_superseded",
                rimz::store::run::RunLifecycle::Turn,
                Some(rimz::agents::capabilities::SESSION_STEP_REFUSED),
                true,
            ),
            (
                "session_signaled_superseded",
                rimz::store::run::RunLifecycle::Session,
                None,
                true,
            ),
        ] {
            let state = tempfile::tempdir().expect("state dir");
            let runtime_root = tempfile::Builder::new()
                .prefix("rr")
                .tempdir_in("/tmp")
                .expect("runtime dir");
            let workspace_id = WorkspaceId::from_project_root(Path::new("/tmp/rimz-run"));
            let paths = rimz::StatePaths::under(workspace_id.clone(), state.path()).expect("paths");
            let runtime = rimz::RuntimePaths::under(workspace_id.clone(), runtime_root.path())
                .expect("runtime");
            paths.ensure_dirs().expect("state dirs");
            runtime.ensure_dirs().expect("runtime dirs");
            let mut record = RunRecord::new(
                workspace_id.clone(),
                AgentKind::new_unchecked("opencode"),
                PermissionMode::Auto,
                "summarize".to_owned(),
                Path::new("/tmp/rimz-run").to_path_buf(),
            );
            record.lifecycle = lifecycle;
            record.status = RunStatus::Failed;
            record.failure_tail = Some("step refused launch".to_owned());
            if superseded_pane {
                record.handed_over_from = Some(own_pane.clone());
            }
            let workflow = rimz::ids::WorkflowRunId::new();
            std::fs::create_dir_all(paths.workflow_run(&workflow).record)
                .expect("unreadable workflow");
            record.workflow_step = Some(rimz::store::workflow_run::Pin {
                run: workflow,
                step: 1,
                attempt: 1,
            });
            let run_id = record.run_id.clone();
            rimz::harness::run::create(&paths, &record).expect("create run");

            let sock_path = {
                let waiter = rimz::harness::run_wake::RunWaiter::bind(
                    &runtime,
                    ExpectedRunFrame {
                        workspace_id: workspace_id.clone(),
                        run_id: run_id.clone(),
                    },
                    rimz::harness::run::RunCancellation::new(),
                )
                .expect("bind waiter");
                waiter.socket_path().to_path_buf()
            };
            let sock = UnixDatagram::bind(&sock_path).expect("bind waiter socket");
            sock.set_nonblocking(true).expect("nonblocking socket");

            let context = RunExecContext {
                run_id: run_id.clone(),
                store: rimz::Store::open(paths.clone(), runtime).expect("store"),
                session_name: "rimz-test".to_owned(),
                workspace: rimz::ResolvedWorkspace {
                    workspace_id: workspace_id.clone(),
                    project_root: Path::new("/tmp/rimz-run").to_path_buf(),
                    cwd_project_root: None,
                    root_class: rimz::workspace::RootClass::Directory,
                    worktree_root: Path::new("/tmp/rimz-run").to_path_buf(),
                    worktree_branch: None,
                    session_name: "rimz-test".to_owned(),
                    mux_hint: None,
                },
            };
            let wakes = Arc::new(AtomicUsize::new(0));
            let subscriber = tracing_subscriber::registry().with(CountWorkflowWakes(wakes.clone()));
            tracing::subscriber::with_default(subscriber, || {
                fail_run_if_child_exited_first(
                    &context,
                    &globals,
                    Duration::ZERO,
                    Some(&own_pane),
                    exit_code,
                );
            });
            let mut buf = [0u8; 512];
            let wake_frame = match sock.recv(&mut buf) {
                Ok(len) => {
                    let frame: rimz::store::run::WakeupFrame =
                        serde_json::from_slice(&buf[..len]).expect("valid wakeup frame");
                    matches!(
                        frame,
                        rimz::store::run::WakeupFrame::RunCompleted {
                            workspace_id: ws,
                            run_id: id,
                            status: RunStatus::Failed,
                        } if ws == workspace_id && id == run_id
                    )
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => false,
                Err(err) => panic!("{label}: unexpected recv error: {err}"),
            };
            results.push((label, wake_frame, wakes.load(Ordering::SeqCst)));
        }
        assert_eq!(
            results,
            vec![
                ("turn_refused", true, 1),
                ("session_refused", true, 1),
                ("turn_signaled", true, 1),
                ("session_signaled", true, 1),
                ("turn_other_exit", true, 1),
                ("session_other_exit", true, 1),
                ("turn_refused_superseded", false, 0),
                ("session_signaled_superseded", false, 0),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn refused_step_fallback_fails_registered_session_run_with_pane_tail() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixDatagram;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tracing_subscriber::prelude::*;

        const CAPTURE_ENV: &str = "RIMZ_TEST_REFUSED_SESSION_FALLBACK";
        if std::env::var_os(CAPTURE_ENV).is_none() {
            let bin = tempfile::tempdir().expect("fake mux dir");
            let tmux = bin.path().join("tmux");
            std::fs::write(
                &tmux,
                "#!/bin/sh\n[ \"$1\" = '-S' ] || exit 1\nshift 3\n[ \"$*\" = 'capture-pane -p -t %7 -S -60' ] || exit 1\nprintf 'rimz: opencode 1.9.0 is older than 2.0.0\\n'\n",
            )
            .expect("fake tmux");
            std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755))
                .expect("executable tmux");
            let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args([
                    "--exact",
                    concat!(
                        module_path!(),
                        "::refused_step_fallback_fails_registered_session_run_with_pane_tail"
                    )
                    .split_once("::")
                    .expect("test module has a crate prefix")
                    .1,
                    "--nocapture",
                ])
                .env("PATH", bin.path())
                .env("XDG_RUNTIME_DIR", bin.path())
                .env("TMUX_PANE", "%7")
                .env(CAPTURE_ENV, "1")
                .output()
                .expect("isolated refused-session-fallback test");
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        struct CountWorkflowWakes(Arc<AtomicUsize>);

        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CountWorkflowWakes {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _context: tracing_subscriber::layer::Context<'_, S>,
            ) {
                event.record(
                    &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                        if field.name() == "message"
                            && format!("{value:?}").contains("could not wake the workflow run")
                        {
                            self.0.fetch_add(1, Ordering::SeqCst);
                        }
                    },
                );
            }
        }

        let state = tempfile::tempdir().expect("state dir");
        let runtime_root = tempfile::Builder::new()
            .prefix("rr")
            .tempdir_in("/tmp")
            .expect("runtime dir");
        let workspace_id = WorkspaceId::from_project_root(Path::new("/tmp/rimz-run"));
        let paths = rimz::StatePaths::under(workspace_id.clone(), state.path()).expect("paths");
        let runtime =
            rimz::RuntimePaths::under(workspace_id.clone(), runtime_root.path()).expect("runtime");
        paths.ensure_dirs().expect("state dirs");
        runtime.ensure_dirs().expect("runtime dirs");
        let mut record = RunRecord::new(
            workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            PermissionMode::Auto,
            "summarize".to_owned(),
            Path::new("/tmp/rimz-run").to_path_buf(),
        );
        record.lifecycle = rimz::store::run::RunLifecycle::Session;
        let workflow = rimz::ids::WorkflowRunId::new();
        std::fs::create_dir_all(paths.workflow_run(&workflow).record).expect("unreadable workflow");
        record.workflow_step = Some(rimz::store::workflow_run::Pin {
            run: workflow,
            step: 1,
            attempt: 1,
        });
        let run_id = record.run_id.clone();
        rimz::harness::run::create(&paths, &record).expect("create run");

        // Register two conversation bindings so the session run is Running, at rest
        // (no snapshot row reads as rest), and carries spend across earlier_sessions.
        for (id, cost) in [("first", 1.25), ("second", 2.5)] {
            let mut ctx = rimz::agents::AgentContext::new("claude", jiff::Timestamp::now());
            ctx.cost = Some(rimz::agents::AgentCost {
                total_cost_usd: Some(cost),
                ..Default::default()
            });
            rimz::store::agent_context::write(&runtime, "claude", id, &ctx, None, false)
                .expect("write context");
            let observation = rimz::agents::AgentLifecycleObservation::new(
                Some(id.into()),
                rimz::agents::LifecycleSignal::Registered,
            );
            rimz::harness::run::record_lifecycle(
                &paths,
                &run_id,
                "claude",
                &observation,
                None,
                || None,
            )
            .expect("register session");
        }
        let before = rimz::harness::run::load(&paths, &run_id).expect("load running session");
        assert_eq!(before.status, RunStatus::Running);
        assert_eq!(before.earlier_sessions.len(), 1);

        let sock_path = {
            let waiter = rimz::harness::run_wake::RunWaiter::bind(
                &runtime,
                ExpectedRunFrame {
                    workspace_id: workspace_id.clone(),
                    run_id: run_id.clone(),
                },
                rimz::harness::run::RunCancellation::new(),
            )
            .expect("bind waiter");
            waiter.socket_path().to_path_buf()
        };
        let sock = UnixDatagram::bind(&sock_path).expect("bind waiter socket");
        sock.set_nonblocking(true).expect("nonblocking socket");

        let context = RunExecContext {
            run_id: run_id.clone(),
            store: rimz::Store::open(paths.clone(), runtime).expect("store"),
            session_name: "rimz-test".to_owned(),
            workspace: rimz::ResolvedWorkspace {
                workspace_id: workspace_id.clone(),
                project_root: Path::new("/tmp/rimz-run").to_path_buf(),
                cwd_project_root: None,
                root_class: rimz::workspace::RootClass::Directory,
                worktree_root: Path::new("/tmp/rimz-run").to_path_buf(),
                worktree_branch: None,
                session_name: "rimz-test".to_owned(),
                mux_hint: None,
            },
        };
        let own_pane = rimz::ids::PaneId::parse("tmux:%7").expect("pane");
        let globals = GlobalFlags {
            mux: Some(MuxName::Tmux),
            zellij: false,
            tmux: false,
            root: None,
            color: crate::cli::ColorWhen::Never,
        };
        let grace = Duration::from_secs(30);
        let wakes = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(CountWorkflowWakes(wakes.clone()));
        let start = Instant::now();
        tracing::subscriber::with_default(subscriber, || {
            fail_run_if_child_exited_first(
                &context,
                &globals,
                grace,
                Some(&own_pane),
                Some(rimz::agents::capabilities::SESSION_STEP_REFUSED),
            );
        });
        assert!(
            start.elapsed() < grace,
            "refused session fallback must skip terminal grace"
        );

        let settled = rimz::harness::run::load(&paths, &run_id).expect("load settled session");
        assert_eq!(settled.status, RunStatus::Failed);
        assert_eq!(
            settled.failure_tail.as_deref(),
            Some("rimz: opencode 1.9.0 is older than 2.0.0")
        );
        assert_eq!(settled.cost_usd, Some(3.75));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);

        let mut buf = [0u8; 512];
        let len = sock.recv(&mut buf).expect("waiter wake frame");
        let frame: rimz::store::run::WakeupFrame =
            serde_json::from_slice(&buf[..len]).expect("valid wakeup frame");
        assert!(matches!(
            frame,
            rimz::store::run::WakeupFrame::RunCompleted {
                workspace_id: ws,
                run_id: id,
                status: RunStatus::Failed,
            } if ws == workspace_id && id == run_id
        ));
    }
}
