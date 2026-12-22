use super::*;
use std::path::PathBuf;

#[test]
fn a_briefing_lists_what_is_outstanding_and_nothing_when_nothing_is() {
    assert_eq!(briefing_section(&[], &[], &[], 0, 0), None);
    let section = briefing_section(&["@otter".into()], &[], &["ci-green".into()], 2, 1).unwrap();
    assert_eq!(
        section,
        "Type: SWAP_BRIEFING\nFrom: @rimz\nContent:\nThis is a fresh session of the same agent; \
         the earlier conversation is gone, and RimZ kept what was outstanding for it.\n\
         - 1 subagent still running (@otter); their results come to you: `rimz subagents list`\n\
         - 1 wait still armed for you (ci-green): `rimz shell list`, `rimz watch list`\n\
         - 2 messages queued for your next turn: `rimz message list`\n\
         Sent into the earlier session and not yet confirmed as read; RimZ sends a \
         message again, a command it does not:\n\
         - 1 message: `rimz message list`\n"
    );
    let origins = crate::store::message::classify_submitted_prompt(&section, &[], &[])
        .into_iter()
        .map(|part| part.origin)
        .collect::<Vec<_>>();
    assert_eq!(
        origins,
        [crate::transcript::SectionOrigin::Notice("@rimz".into())],
        "the briefing reads as an @rimz notice, never as the user"
    );
}

/// The briefing lists the waits the agent armed itself: a team member whose only outstanding
/// row is its team's signal binding gets none, and a loop row targeting it stays out too.
#[test]
fn a_briefing_lists_only_the_waits_its_agent_armed_itself() {
    use crate::harness::schedule::arm::{
        ArmOutcome, DeliveryName, DeliveryPrompt, DeliveryProvenance, DeliverySpec,
        DeliveryTrigger, SubscriptionLifetime, arm_delivery,
    };
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let paths = crate::StatePaths::for_project_root(dir.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state(&paths).unwrap();
    let store = crate::Store::open(paths, runtime).unwrap();
    store.record_workspace(&workspace).unwrap();
    let mut coder = crate::testkit::agent_state("claude", "sess-coder", jiff::Timestamp::now());
    coder.launch_id = Some("launch_coder".into());
    coder.name = Some("coder".to_owned());
    coder.team = Some("forge".to_owned());
    coder.role = Some("coder".to_owned());
    coder.worktree_path = Some(dir.path().display().to_string());
    crate::testkit::set_trunk(&mut coder);
    let team: crate::config::Team = toml::from_str(
        r#"
        [[roles]]
        role = "coder"
        profile = "codex"
        signals = [{ signal = "ci.failed", match = { branch = "main" } }]
        "#,
    )
    .unwrap();
    let agents = std::slice::from_ref(&coder);
    let armed =
        crate::harness::schedule::team::arm_member(&workspace, agents, &coder, &team).unwrap();
    assert_eq!(armed, 1);
    let briefing = || swap_briefing(&store, &coder, agents, dir.path(), None).unwrap();
    assert_eq!(
        briefing(),
        None,
        "a team binding alone is not the member's own wait"
    );

    let target = crate::config::TaskTarget {
        kind: coder.kind.clone(),
        session: coder.launch_key().clone(),
        handle: "@coder".to_owned(),
    };
    let catalog = crate::harness::schedule::catalog::TaskCatalog::load(Some(dir.path())).unwrap();
    catalog
        .replace_machine(
            "nightly-check",
            &crate::config::TaskEntry {
                cron: Some("*/30 * * * *".to_owned()),
                prompt: Some("check the build".to_owned()),
                wait: Some(target.clone()),
                root: dir.path().to_path_buf(),
                ..Default::default()
            },
        )
        .unwrap();
    let ArmOutcome::Armed { name: own, .. } = arm_delivery(
        &workspace,
        DeliverySpec {
            name: DeliveryName::Mint,
            label: None,
            target,
            trigger: DeliveryTrigger::Condition {
                expr: crate::harness::when::WhenExpr::parse(&["pr=merged".to_owned()]).unwrap(),
                hold: None,
                lifetime: SubscriptionLifetime::Once,
                check_in: None,
            },
            prompt: DeliveryPrompt::None,
            provenance: DeliveryProvenance::SelfWait { reader: None },
            deadline: None,
            expires: None,
            max_strikes: None,
        },
    )
    .unwrap() else {
        panic!("the self wait is armed");
    };
    let names = crate::harness::schedule::catalog::TaskCatalog::load(Some(dir.path()))
        .unwrap()
        .visible()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    let briefing = briefing().unwrap_or_default();
    assert_eq!(
        briefing
            .lines()
            .filter(|line| line.starts_with("- "))
            .collect::<Vec<_>>(),
        [format!(
            "- 1 wait still armed for you ({own}): `rimz shell list`, `rimz watch list`"
        )],
        "rows armed: {names:?}"
    );
}

#[test]
fn a_briefing_counts_owed_child_answers_and_only_conversation_messages() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = crate::WorkspaceId::from_project_root(dir.path());
    let store = crate::Store::open(
        crate::StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap(),
        crate::RuntimePaths::under(workspace_id.clone(), &dir.path().join("runtime")).unwrap(),
    )
    .unwrap();
    let parent = crate::testkit::agent_state("claude", "parent", jiff::Timestamp::now());
    let child = ended_child(&store, "child", "kit", "parent", 1);
    let mut run = child_run(&child);
    run.status = crate::store::run::RunStatus::Completed;
    crate::harness::run::create(store.paths(), &run).unwrap();
    let message = |text: &str| {
        crate::store::message::MessageRecord::new_for_card(
            workspace_id.clone(),
            parent.kind.clone(),
            parent.agent_id.clone(),
            None,
            text.to_owned(),
            crate::store::message::DeliveryGate::Done,
        )
    };
    let mut notice = message("a system notice");
    notice.sender = crate::store::message::MessageSender::System;
    for queued in [message("rebase first"), notice] {
        store.queue_message(&queued, "session").unwrap();
    }
    let briefing = swap_briefing(
        &store,
        &parent,
        std::slice::from_ref(&parent),
        dir.path(),
        None,
    )
    .unwrap()
    .unwrap();
    let lines = briefing.lines().filter(|line| line.starts_with("- "));
    assert_eq!(
        lines.collect::<Vec<_>>(),
        [
            "- 1 subagent finished with its answer still owed to you (@kit): \
             `rimz subagents list`",
            "- 1 message queued for your next turn: `rimz message list`",
        ]
    );
}

/// A depth-1 subagent's Runtime rows drop its ended grandchild, whose parent
/// is not a visible root; the briefing still lists the answer it owes.
#[test]
fn a_subagents_briefing_lists_an_ended_grandchilds_owed_answer() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = crate::WorkspaceId::from_project_root(dir.path());
    let store = crate::Store::open(
        crate::StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap(),
        crate::RuntimePaths::under(workspace_id, &dir.path().join("runtime")).unwrap(),
    )
    .unwrap();
    observe_child(
        &store,
        "sub",
        "otter",
        "root",
        1,
        0,
        crate::agents::LifecycleSignal::Registered,
    );
    let parent = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|agent| agent.agent_id == "sub")
        .unwrap()
        .clone();
    let grandchild = ended_child(&store, "grand", "kit", "sub", 2);
    let mut run = child_run(&grandchild);
    run.status = crate::store::run::RunStatus::Completed;
    crate::harness::run::create(store.paths(), &run).unwrap();
    let briefing = swap_briefing(
        &store,
        &parent,
        std::slice::from_ref(&parent),
        dir.path(),
        None,
    )
    .unwrap()
    .unwrap_or_default();
    assert!(
        briefing.contains("answer still owed to you (@kit)"),
        "{briefing}"
    );
}

/// A child swapped under its launch keeps its replaced row beside its holder,
/// and both match its run by name: the run's answer is owed by a finished
/// child only once the holder has ended too.
#[test]
fn a_briefing_lists_a_swapped_childs_answer_as_owed_only_once_its_holder_ended() {
    use crate::agents::LifecycleSignal::{Ended, Registered};

    let dir = tempfile::tempdir().unwrap();
    let workspace_id = crate::WorkspaceId::from_project_root(dir.path());
    let store = crate::Store::open(
        crate::StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap(),
        crate::RuntimePaths::under(workspace_id, &dir.path().join("runtime")).unwrap(),
    )
    .unwrap();
    let parent = crate::testkit::agent_state("claude", "parent", jiff::Timestamp::now());
    let launch = |session: &str, epoch: u32| {
        let payload = serde_json::from_value(serde_json::json!({
            "agent_id": session, "agent_name": "kit", "launch_id": "launch-kit",
            "state": "bound", "epoch": epoch, "parent_agent_id": "parent",
            "parent_agent_kind": "claude", "launch_depth": 1,
        }))
        .unwrap();
        store
            .append_event(&crate::store::event::EventEnvelope::agent_launched(
                store.paths().workspace_id.clone(),
                "session",
                &crate::ids::AgentKind::new_unchecked("claude"),
                payload,
            ))
            .unwrap();
    };
    launch("replaced", 0);
    observe_child(&store, "replaced", "kit", "parent", 1, 0, Registered);
    observe_child(&store, "replaced", "kit", "parent", 1, 0, Ended);
    launch("holder", 1);
    observe_child(&store, "holder", "kit", "parent", 1, 1, Registered);
    let holder = store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|agent| agent.agent_id == "holder")
        .unwrap()
        .clone();
    let mut run = child_run(&holder);
    run.agent_name = Some("kit".into());
    run.status = crate::store::run::RunStatus::Completed;
    crate::harness::run::create(store.paths(), &run).unwrap();
    let owed = || {
        swap_briefing(
            &store,
            &parent,
            std::slice::from_ref(&parent),
            dir.path(),
            None,
        )
        .unwrap()
        .unwrap_or_default()
        .contains("answer still owed to you (@kit)")
    };
    assert!(
        !owed(),
        "the live holder's answer is not a finished child's"
    );
    observe_child(&store, "holder", "kit", "parent", 1, 1, Ended);
    assert!(owed(), "once its holder ended, the child's answer is owed");
}

#[test]
fn restart_cell_carries_the_current_postures_auto_compact_count() {
    let mut agent = crate::testkit::agent_state("claude", "a1", jiff::Timestamp::UNIX_EPOCH);
    agent.profile = Some("worker".into());
    let profiles = serde_json::from_value(serde_json::json!({
        "worker": {"agent": "claude", "auto-compact": "372k"}
    }))
    .unwrap();
    let posture = crate::harness::resume::resolve_posture(
        crate::harness::resume::PostureRequest {
            record: None,
            profile: agent.profile.as_deref(),
            kind: &agent.kind,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &profiles,
        None,
    );
    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    let Cell::Agent(cell) = restart_cell(&agent, &posture) else {
        panic!("agent cell")
    };
    let request = fresh_launch_request(&agent, Cell::Agent(cell.clone()), None).unwrap();
    assert_eq!(
        (
            cell.auto_compact.as_deref(),
            serde_json::to_value(request.launch.record.unwrap()).unwrap()["auto_compact"].as_u64(),
        ),
        (Some("372000"), Some(372_000))
    );
    assert!(
        cell.args
            .windows(2)
            .any(|args| args == ["--autocompact", "372000"])
    );
}

#[test]
fn restart_cell_and_relaunch_request_carry_replayed_middleware_stamp() {
    let mut agent =
        crate::testkit::agent_state("claude", "a1", jiff::Timestamp::from_second(1).unwrap());
    agent.profile = Some("worker".into());
    agent.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("sonnet".into()),
        ..Default::default()
    }));
    let stamp = crate::agents::MiddlewareStamp::new(
        vec![crate::agents::MiddlewareFieldChange {
            field: "model".into(),
            before: None,
            after: Some(crate::agents::MiddlewareValue::String("sonnet".into())),
        }],
        vec!["pinned".into()],
    );
    agent.middleware = Some(Box::new(stamp.clone()));
    let labels: std::collections::BTreeSet<String> = ["acct:work", "heavy"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    agent.labels = labels.clone();
    let profiles = serde_json::from_value(serde_json::json!({
        "worker": {"agent": "claude", "model": "sonnet"}
    }))
    .unwrap();
    let posture = member_posture(
        &agent,
        &profiles,
        None,
        &Default::default(),
        &Default::default(),
    );
    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    assert_eq!(posture.launch.labels, labels);
    let cell_wrapper = restart_cell(&agent, &posture);
    let Cell::Agent(cell) = cell_wrapper.clone() else {
        panic!("agent cell")
    };
    let cell_stamp = cell
        .launch
        .middleware
        .as_deref()
        .expect("restart_cell preserves middleware stamp");
    assert_eq!(cell_stamp, &stamp);
    assert!(!cell_stamp.records_assist());
    assert_eq!(cell.launch.labels, labels);
    let fresh_req = fresh_launch_request(&agent, cell_wrapper, posture.launch.mode)
        .expect("fresh launch request");
    assert_eq!(fresh_req.launch.labels, labels);

    let exec = relaunch_request(
        &agent,
        &posture,
        crate::harness::launch::ExecAction::Resume {
            session_id: "a1".into(),
            extra_args: Vec::new(),
        },
        None,
        None,
    );
    let exec_stamp = exec
        .identity
        .params
        .middleware
        .as_deref()
        .expect("relaunch_request preserves middleware stamp");
    assert_eq!(exec_stamp, &stamp);
    assert!(!exec_stamp.records_assist());
    assert_eq!(exec.identity.params.labels, labels);
}

#[test]
fn restart_requests_preserve_automation_for_resumed_and_fresh_sessions() {
    let stamp = serde_json::json!({"by": "workflow", "workflow": "land", "step": "triage"});
    let mut value = serde_json::to_value(crate::testkit::agent_state(
        "claude",
        "a1",
        jiff::Timestamp::UNIX_EPOCH,
    ))
    .unwrap();
    value["automation"] = stamp.clone();
    let agent = serde_json::from_value(value).unwrap();
    let posture = ResumePosture {
        launch: Default::default(),
        degraded: None,
    };
    let mut actual: Vec<_> = [
        ExecAction::Resume {
            session_id: "a1".into(),
            extra_args: Vec::new(),
        },
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    ]
    .into_iter()
    .map(|action| {
        let request = relaunch_request(&agent, &posture, action, None, None);
        serde_json::to_value(request.identity.params).unwrap()["automation"].clone()
    })
    .collect();
    let Cell::Agent(cell) = restart_cell(&agent, &posture) else {
        panic!("agent cell")
    };
    actual.push(serde_json::to_value(cell.launch).unwrap()["automation"].clone());
    assert_eq!(actual, vec![stamp.clone(), stamp.clone(), stamp]);
}

#[test]
fn relaunch_request_replays_loop_sections_without_replaying_supervision() {
    let mut agent = crate::testkit::agent_state("claude", "a1", jiff::Timestamp::UNIX_EPOCH);
    agent.name = Some("otter".to_owned());
    agent.role = Some("coder".to_owned());
    // A relaunch copies the lane without admitting it again, so a name a
    // worktree has since claimed stays the agent's lane.
    agent.lane = Some(
        serde_json::from_value(
            serde_json::json!({"home": "trunk", "path": "/repo", "name": "auth"}),
        )
        .expect("lane"),
    );
    // A restart replays the session's context, not the fire's supervision.
    agent.loop_task = Some("fixer".to_owned());
    let posture = ResumePosture {
        launch: crate::harness::plan::ResumeLaunchPosture {
            args: vec!["--model".to_owned(), "opus".to_owned()],
            system_prompt_file: Some("/prompts/coder.md".into()),
            append_system_prompt_files: vec!["/prompts/extra.md".into()],
            team_prompt: Some(crate::harness::team_prompt::TeamPrompt {
                consensus: crate::harness::team_prompt::Consensus::BuiltIn,
                files: vec!["/prompts/team.md".into()],
            }),
            skills: Some(vec!["merge".parse().unwrap()]),
            allowed_tools: Some(vec!["Read".parse().unwrap()]),
            isolation_default: Some(crate::config::Isolation::Scoped),
            model: Some("opus".to_owned()),
            record: Some(Box::new(
                serde_json::from_value(serde_json::json!({
                    "model": null, "effort": null, "agent": null,
                    "loop_section": "The original loop fire"
                }))
                .unwrap(),
            )),
            ..Default::default()
        },
        degraded: None,
    };
    let action = ExecAction::Resume {
        session_id: "a1".to_owned(),
        extra_args: Vec::new(),
    };

    let request = relaunch_request(&agent, &posture, action, None, None);
    let expected = Some(crate::harness::launch::ReminderSection::Loop(
        "The original loop fire".into(),
    ));
    let fresh = relaunch_request(
        &agent,
        &posture,
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
        None,
        None,
    );
    assert_eq!(
        fresh.reminder_section, expected,
        "fresh fallback keeps the loop context"
    );
    assert_eq!(
        fresh.identity.params.lane, agent.lane,
        "fresh fallback keeps the lane"
    );

    let Cell::Agent(cell) = restart_cell(&agent, &posture) else {
        panic!("agent cell")
    };
    assert_eq!(cell.allowed_tools, posture.launch.allowed_tools);

    assert_eq!(
        request,
        ExecRequest {
            result_file: None,
            unload_wake: None,
            discarded_legacy_agent: None,
            degraded_to_bare: false,
            isolation_default: Some(crate::config::Isolation::Scoped),
            kind: agent.kind.clone(),
            action: ExecAction::Resume {
                session_id: "a1".to_owned(),
                extra_args: posture.launch.args.clone(),
            },
            system_prompt_file: posture.launch.system_prompt_file.clone(),
            append_system_prompt_files: posture.launch.append_system_prompt_files.clone(),
            team_prompt: posture.launch.team_prompt.clone(),
            machine_teams: posture.launch.machine_teams,
            skills: posture.launch.skills.clone(),
            seat_consensus_skill: posture.launch.seat_consensus_skill,
            mcps: None,
            no_skill_tool: posture.launch.no_skill_tool,
            rimz_capabilities: posture.launch.rimz_capabilities.clone(),
            allowed_tools: posture.launch.allowed_tools.clone(),
            tools: posture.launch.tools.clone(),
            provider_account: crate::harness::launch::ProviderAccountState::Unbound,
            run_id: None,
            worktree_path: None,
            close_pane_on_exit: true,
            exit_on_run_completion: false,
            subagent: false,
            continue_session: false,
            no_continue: false,
            follow_up_message: None,
            reminder_section: expected,
            identity: crate::harness::launch::ExecIdentity {
                row_key: None,
                resume_model_override: false,
                name: Some("otter".to_owned()),
                name_explicit: agent.name_explicit,
                launch_id: None,
                params: crate::agents::LaunchParams {
                    role: Some("coder".to_owned()),
                    model: Some("opus".to_owned()),
                    loop_task: Some("fixer".to_owned()),
                    lane: agent.lane.clone(),
                    record: posture.launch.record.clone(),
                    ..Default::default()
                },
            },
        }
    );
}

/// Append one lifecycle observation of a launched child of `parent`.
fn observe_child(
    store: &crate::Store,
    session: &str,
    name: &str,
    parent: &str,
    depth: u8,
    epoch: u32,
    signal: crate::agents::LifecycleSignal,
) {
    let kind = crate::ids::AgentKind::new_unchecked("claude");
    let mut observation =
        crate::agents::AgentLifecycleObservation::new(Some(session.into()), signal);
    observation.agent_name = Some(name.into());
    observation.launch_id = Some(format!("launch-{name}").into());
    observation.launch.epoch = Some(epoch);
    observation.launch.parent_agent_id = Some(parent.into());
    observation.launch.parent_agent_kind = Some(kind.clone());
    observation.launch.launch_depth = Some(depth);
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "session",
            agent_kind: kind,
            event_name: "SessionStart",
            observation: &observation,
            spawned_subagents: &[],
        })
        .unwrap();
}

/// A launched child of `parent` that registered and ended, as the store holds it.
fn ended_child(
    store: &crate::Store,
    session: &str,
    name: &str,
    parent: &str,
    depth: u8,
) -> AgentState {
    for signal in [
        crate::agents::LifecycleSignal::Registered,
        crate::agents::LifecycleSignal::Ended,
    ] {
        observe_child(store, session, name, parent, depth, 0, signal);
    }
    store
        .audit_rows()
        .unwrap()
        .iter()
        .find(|agent| agent.agent_id == session)
        .unwrap()
        .clone()
}

fn child_run(child: &AgentState) -> crate::store::run::RunRecord {
    let mut run = crate::store::run::RunRecord::new(
        crate::ids::WorkspaceId::from_project_root(Path::new("/tmp")),
        child.kind.clone(),
        PermissionMode::Auto,
        "task".to_owned(),
        PathBuf::from("/tmp"),
    );
    run.agent_id = Some(child.agent_id.clone());
    run
}

#[test]
fn a_handed_over_child_carries_its_run_and_a_settled_one_carries_none() {
    let mut child = crate::testkit::agent_state("claude", "child", jiff::Timestamp::UNIX_EPOCH);
    child.parent_agent_id = Some("parent".into());
    child.parent_agent_kind = Some(child.kind.clone());
    child.launch_depth = Some(1);
    let request = relaunch_request(
        &child,
        &ResumePosture::default(),
        ExecAction::Resume {
            session_id: child.agent_id.to_string(),
            extra_args: Vec::new(),
        },
        None,
        None,
    );
    let summary = |request: &ExecRequest| {
        (
            request.subagent,
            request.run_id.clone(),
            request.close_pane_on_exit,
            request.exit_on_run_completion,
            request.follow_up_message.clone(),
        )
    };
    // Explain builds this request and never hands a run over; a molt adds only the run of a
    // workflow step its workflow run still holds (`harness::run::held_step_run`).
    assert_eq!(summary(&request), (true, None, true, false, None));

    let mut run = child_run(&child);
    run.result_file = Some(PathBuf::from("/state/tmp/parent/child.output"));
    run.self_cleanup = true;
    let handed = with_run(request.clone(), &run);
    assert_eq!(
        handed.result_file, run.result_file,
        "a restart names the same result file"
    );
    assert_eq!(
        summary(&handed),
        (true, Some(run.run_id.clone()), true, true, None)
    );
    // A run whose pane outlives it, a staying workflow step's, keeps its pane on a restart.
    run.self_cleanup = false;
    let kept = with_run(request, &run);
    assert_eq!(
        (
            kept.run_id,
            kept.close_pane_on_exit,
            kept.exit_on_run_completion
        ),
        (Some(run.run_id.clone()), false, false)
    );
}

#[test]
fn relaunch_request_does_not_treat_a_peer_as_a_child() {
    let mut peer = crate::testkit::agent_state("claude", "peer", jiff::Timestamp::UNIX_EPOCH);
    peer.launch_depth = Some(1);
    peer.launched_by = Some(crate::agents::LaunchedBy {
        kind: peer.kind.clone(),
        agent_id: "launcher".into(),
    });

    let request = relaunch_request(
        &peer,
        &ResumePosture::default(),
        ExecAction::Resume {
            session_id: peer.agent_id.to_string(),
            extra_args: Vec::new(),
        },
        None,
        None,
    );

    assert!(!request.subagent);
}

#[test]
fn restart_posture_uses_the_profile_table_of_the_launch_doorway() {
    let dir = tempfile::tempdir().unwrap();
    let workspace =
        crate::WorkspaceResolver::resolve_under(dir.path(), None, &dir.path().join("rimz-home"))
            .unwrap();
    let mut machine = crate::config::MachineConfig::default();
    for (profiles, tool) in [
        (&mut machine.agents.profiles, "Bash"),
        (&mut machine.subagents.profiles, "Read"),
    ] {
        let mut profile: crate::config::Profile = toml::from_str("agent = 'claude'").unwrap();
        profile.allowed_tools = Some(vec![tool.parse().unwrap()]);
        profiles.0.insert("worker".to_owned(), profile);
    }
    let mut child = crate::testkit::agent_state("claude", "child", jiff::Timestamp::UNIX_EPOCH);
    child.profile = Some("worker".to_owned());
    child.parent_agent_id = Some("parent".into());
    child.parent_agent_kind = Some(child.kind.clone());
    child.launch_depth = Some(1);
    let mut peer = child.clone();
    peer.parent_agent_id = None;
    peer.parent_agent_kind = None;
    peer.launched_by = Some(crate::agents::LaunchedBy {
        kind: peer.kind.clone(),
        agent_id: "launcher".into(),
    });
    let mut top_level = peer.clone();
    top_level.launch_depth = None;
    top_level.launched_by = None;
    let mut fork = peer.clone();
    fork.profile_scope = Some(ProfileScope::Subagents);

    let tools = [&child, &peer, &top_level, &fork].map(|agent| {
        restart_posture(agent, &[], &workspace.project_root, &machine)
            .unwrap()
            .0
            .launch
            .allowed_tools
    });

    assert_eq!(
        tools,
        [
            Some(vec!["Read".parse().unwrap()]),
            Some(vec!["Bash".parse().unwrap()]),
            Some(vec!["Bash".parse().unwrap()]),
            Some(vec!["Read".parse().unwrap()]),
        ]
    );
}

#[test]
fn restart_posture_keeps_a_team_role_childs_agent_profile() {
    let dir = tempfile::tempdir().unwrap();
    let workspace =
        crate::WorkspaceResolver::resolve_under(dir.path(), None, &dir.path().join("rimz-home"))
            .unwrap();
    let mut machine = crate::config::MachineConfig::default();
    let mut profile: crate::config::Profile = toml::from_str("agent = 'claude'").unwrap();
    profile.allowed_tools = Some(vec!["Read".parse().unwrap()]);
    machine
        .agents
        .profiles
        .0
        .insert("claude-agent".to_owned(), profile);
    machine.agents.teams.0.insert(
        "forge".to_owned(),
        toml::from_str(
            "leader = 'reviewer'\nroles = [{ role = 'reviewer', profile = 'claude-agent' }]",
        )
        .unwrap(),
    );
    let launch = crate::config::effective::load(&machine, &workspace.project_root).unwrap();
    let resolved = crate::harness::plan::resolve_launch(
        &launch,
        crate::config::effective::ProfileScope::Subagents,
        &machine.agents.commands,
        Some("forge.reviewer"),
        &crate::config::Selection::default(),
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .unwrap();
    let cell = resolved.layout.agent_cells().next().unwrap();
    let mut child = crate::testkit::agent_state("claude", "child", jiff::Timestamp::UNIX_EPOCH);
    child.profile = cell.launch.profile.clone();
    child.role = cell.launch.role.clone();
    child.parent_agent_id = Some("parent".into());
    child.parent_agent_kind = Some(child.kind.clone());
    child.launch_depth = Some(1);

    let mut fork = child.clone();
    fork.parent_agent_id = None;
    fork.parent_agent_kind = None;
    fork.profile_scope = Some(ProfileScope::Subagents);
    let actual = [&child, &fork].map(|agent| {
        let (posture, _) = restart_posture(agent, &[], &workspace.project_root, &machine).unwrap();
        (posture.degraded, posture.launch.allowed_tools)
    });
    assert_eq!(
        actual,
        std::array::from_fn::<_, 2, _>(|_| { (None, Some(vec!["Read".parse().unwrap()])) })
    );
}

#[test]
fn relaunch_requests_preserve_a_forks_profile_scope_without_child_treatment() {
    let mut agent = crate::testkit::agent_state("claude", "fork", jiff::Timestamp::UNIX_EPOCH);
    agent.profile_scope = Some(ProfileScope::Subagents);
    let posture = ResumePosture::default();
    let actual = [
        ExecAction::Resume {
            session_id: "fork".into(),
            extra_args: Vec::new(),
        },
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
    ]
    .map(|action| {
        let request = relaunch_request(&agent, &posture, action, None, None);
        assert!(!request.subagent);
        request.identity.params.profile_scope
    });
    let fresh = fresh_launch_request(&agent, restart_cell(&agent, &posture), None).unwrap();
    assert_eq!(
        [actual[0], actual[1], fresh.launch.profile_scope],
        [Some(ProfileScope::Subagents); 3]
    );
}

#[test]
fn restart_posture_refuses_failed_kind_chains_before_degrading() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("agents")).unwrap();
    std::fs::write(dir.path().join("agents/claude.md"), "invalid frontmatter").unwrap();
    std::fs::create_dir(dir.path().join("teams")).unwrap();
    std::fs::write(dir.path().join("teams/crew.md"), "invalid frontmatter").unwrap();
    let workspace =
        crate::WorkspaceResolver::resolve_under(dir.path(), None, &dir.path().join("rimz-home"))
            .unwrap();
    let mut machine =
        crate::config::MachineConfig::parse_text(&dir.path().join("config.toml"), "", dir.path())
            .unwrap();
    for profiles in [
        &mut machine.agents.profiles,
        &mut machine.subagents.profiles,
    ] {
        for (name, kind) in [("worker", "claude"), ("safe", "codex")] {
            profiles.0.insert(
                name.into(),
                toml::from_str(&format!("agent = '{kind}'")).unwrap(),
            );
        }
    }
    let mut direct = crate::testkit::agent_state("claude", "direct", jiff::Timestamp::UNIX_EPOCH);
    direct.profile = Some("worker".into());
    let mut child = direct.clone();
    child.parent_agent_id = Some("parent".into());
    child.parent_agent_kind = Some(child.kind.clone());
    child.launch_depth = Some(1);
    let mut bare = direct.clone();
    bare.profile = None;
    bare.record = Some(Box::default());
    let mut overridden =
        crate::testkit::agent_state("codex", "override", jiff::Timestamp::UNIX_EPOCH);
    overridden.profile = Some("safe".into());
    overridden.record = Some(Box::new(crate::agents::LaunchRecord {
        agent: Some("worker".into()),
        ..Default::default()
    }));
    let mut rebased = overridden.clone();
    rebased.profile = Some("worker".into());
    rebased.record.as_mut().unwrap().agent = Some("codex".into());
    let actual = [&direct, &child, &bare, &overridden, &rebased].map(|agent| {
        restart_posture(agent, &[], &workspace.project_root, &machine)
            .err()
            .map(|error| error.to_string())
    });
    let mut legacy = bare;
    legacy.record = None;
    assert!(
        restart_posture(&legacy, &[], &workspace.project_root, &machine)
            .unwrap()
            .0
            .degraded
            .is_none()
    );
    // Legacy `record.agent = Some("worker")` on a healthy `codex` seat is discarded under D6
    // rather than refusing on `claude.md`; `rebased` still refuses via its launched `worker`
    // profile.
    assert_eq!(
        Vec::from(actual),
        vec![
            machine.definition_failure_for("claude"),
            machine.definition_failure_for("claude"),
            machine.definition_failure_for("claude"),
            None,
            machine.definition_failure_for("claude"),
        ]
    );
    let mut team_seat =
        crate::testkit::agent_state("codex", "team-seat", jiff::Timestamp::UNIX_EPOCH);
    team_seat.profile = Some("crew.lead".into());
    team_seat.team = Some("crew".into());
    team_seat.role = Some("lead".into());
    assert_eq!(
        restart_posture(&team_seat, &[], &workspace.project_root, &machine)
            .err()
            .map(|error| error.to_string()),
        machine.definition_failure_for("crew")
    );
}

#[test]
fn restart_posture_resolves_subagent_recorded_override_from_agents_table() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("rimz-home");
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::create_dir_all(home.join("subagents")).unwrap();
    std::fs::write(
        home.join("agents/claude.md"),
        "---\ndescription: Claude base\n---\nClaude house.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("agents/codex.md"),
        "---\ndescription: Codex base\n---\nCodex house.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("agents/astra.md"),
        "---\ndescription: Astra\nharness: codex\nmodel: astra\neffort: low\ntools: [Bash, Read]\n---\nAstra craft.\n",
    )
    .unwrap();
    std::fs::write(
        home.join("subagents/advisor.md"),
        "---\ndescription: Advisor\nharness: claude\nmodel: opus\neffort: high\ntools: [Read]\n---\nAdvise.\n",
    )
    .unwrap();
    let workspace = crate::WorkspaceResolver::resolve_under(dir.path(), None, &home).unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();

    let mut child = crate::testkit::agent_state("codex", "child", jiff::Timestamp::UNIX_EPOCH);
    child.profile = Some("advisor".into());
    child.parent_agent_id = Some("parent".into());
    child.parent_agent_kind = Some(crate::ids::AgentKind::new_unchecked("claude"));
    child.launch_depth = Some(1);
    child.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("astra".into()),
        effort: Some("high".into()),
        agent: Some("astra".into()),
        ..Default::default()
    }));
    let mut forked = child.clone();
    forked.parent_agent_id = None;
    forked.parent_agent_kind = None;
    forked.launch_depth = None;
    forked.profile_scope = Some(ProfileScope::Subagents);

    for agent in [&child, &forked] {
        let (posture, warning) =
            restart_posture(agent, &[], &workspace.project_root, &machine).unwrap();
        assert!(warning.is_none(), "{warning:?}");
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
        assert_eq!(posture.launch.model.as_deref(), Some("astra"));
        assert_eq!(posture.launch.effort.as_deref(), Some("high"));
        assert!(
            posture
                .launch
                .system_prompt_file
                .as_ref()
                .is_some_and(|src| src.origin().ends_with("agents/codex.md")),
            "{:?}",
            posture.launch.system_prompt_file
        );
        assert!(
            posture
                .launch
                .append_system_prompt_files
                .iter()
                .any(|src| src.origin().ends_with("subagents/advisor.md")),
            "{:?}",
            posture.launch.append_system_prompt_files
        );
    }

    // A recorded agents-table override whose harness base failed must refuse before degrading.
    let bad_dir = tempfile::tempdir().unwrap();
    let bad_home = bad_dir.path().join("rimz-home");
    std::fs::create_dir_all(bad_home.join("agents")).unwrap();
    std::fs::write(bad_home.join("agents/codex.md"), "invalid frontmatter").unwrap();
    let bad_ws = crate::WorkspaceResolver::resolve_under(bad_dir.path(), None, &bad_home).unwrap();
    let mut bad_machine =
        crate::config::MachineConfig::parse_text(&bad_home.join("config.toml"), "", &bad_home)
            .unwrap();
    bad_machine.subagents.profiles.0.insert(
        "advisor".into(),
        toml::from_str("agent = 'claude'").unwrap(),
    );
    bad_machine
        .agents
        .profiles
        .0
        .insert("astra".into(), toml::from_str("agent = 'codex'").unwrap());
    let err = restart_posture(&child, &[], &bad_ws.project_root, &bad_machine)
        .expect_err("failed harness base on agents override must refuse");
    assert_eq!(
        Some(err.to_string()),
        bad_machine.definition_failure_for("codex")
    );
}

#[test]
fn restart_replays_recorded_code_mode_over_differing_profile() {
    let codex_on = ["-c", "features.code_mode_only=true"];
    let codex_off = [
        "-c",
        "features.code_mode=false",
        "-c",
        "features.code_mode_only=false",
    ];
    let has = |args: &[String], needle: &[&str]| {
        args.windows(needle.len())
            .any(|win| win.iter().zip(needle).all(|(a, b)| a == b))
    };

    let mut results = Vec::new();
    for (profile_cm, recorded, want_launch, want_record) in [
        ("off", Some(Some(true)), Some(true), Some(true)),
        ("on", Some(Some(false)), Some(false), Some(false)),
        ("off", Some(None), Some(false), None),
        ("off", None, Some(false), None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("rimz-home");
        std::fs::create_dir_all(home.join("agents")).unwrap();
        std::fs::write(
            home.join("agents/coder.md"),
            format!("---\ndescription: Coder\nharness: codex\ncode-mode: {profile_cm}\n---\n"),
        )
        .unwrap();
        let workspace = crate::WorkspaceResolver::resolve_under(dir.path(), None, &home).unwrap();
        let machine =
            crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
        let mut agent = crate::testkit::agent_state("codex", "s1", jiff::Timestamp::UNIX_EPOCH);
        agent.profile = Some("coder".into());
        agent.record = recorded.map(|code_mode| {
            Box::new(crate::agents::LaunchRecord {
                code_mode,
                ..Default::default()
            })
        });

        let (posture, warning) =
            restart_posture(&agent, &[], &workspace.project_root, &machine).unwrap();
        assert!(warning.is_none(), "{warning:?}");
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);

        let Cell::Agent(cell) = restart_cell(&agent, &posture) else {
            panic!("restart_cell must return Cell::Agent");
        };
        let req = relaunch_request(
            &agent,
            &posture,
            ExecAction::Resume {
                session_id: "s1".into(),
                extra_args: Vec::new(),
            },
            None,
            None,
        );
        let ExecAction::Resume { extra_args, .. } = &req.action else {
            panic!("expected Resume action");
        };
        results.push((
            (profile_cm, recorded),
            (
                posture.launch.code_mode,
                posture.launch.record.as_deref().and_then(|r| r.code_mode),
                cell.launch.code_mode,
                cell.launch.record.as_deref().and_then(|r| r.code_mode),
                req.identity.params.code_mode,
                req.identity
                    .params
                    .record
                    .as_deref()
                    .and_then(|r| r.code_mode),
                has(extra_args, &codex_on),
                has(extra_args, &codex_off),
            ),
            (
                want_launch,
                want_record,
                want_launch,
                want_record,
                want_launch,
                want_record,
                want_launch == Some(true),
                want_launch == Some(false),
            ),
        ));
    }
    assert_eq!(
        results
            .iter()
            .map(|(k, got, _)| (*k, *got))
            .collect::<Vec<_>>(),
        results
            .iter()
            .map(|(k, _, want)| (*k, *want))
            .collect::<Vec<_>>(),
    );
}

#[test]
fn fresh_relaunch_exec_uses_the_allocated_login() {
    let agent = crate::testkit::agent_state("claude", "old", jiff::Timestamp::UNIX_EPOCH);
    for allocated in [Some("team".parse().unwrap()), None] {
        let identity = AgentLaunchIdentity {
            launch_id: None,
            kind: agent.kind.clone(),
            agent_id: "new".into(),
            name: "otter".to_owned(),
            name_explicit: false,
            launch: crate::agents::LaunchParams {
                login: allocated.clone(),
                ..Default::default()
            },
            run_id: None,
            prompt: None,
        };
        let request = relaunch_request(
            &agent,
            &ResumePosture::default(),
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
            Some("work".parse().unwrap()),
            Some(&identity),
        );
        assert_eq!(
            request.identity.params.login, allocated,
            "exec and the allocated stamp must use the same account"
        );
    }
}

#[test]
fn restart_posture_keeps_the_team_prompt_layer() {
    let dir = tempfile::tempdir().unwrap();
    let workspace =
        crate::WorkspaceResolver::resolve_under(dir.path(), None, &dir.path().join("rimz-home"))
            .unwrap();
    let prompt = dir.path().join("base.md");
    std::fs::write(&prompt, "Base instructions.").unwrap();
    let mut machine = crate::config::MachineConfig::default();
    let mut profile: crate::config::Profile = toml::from_str("agent = 'claude'").unwrap();
    profile.system_prompt_file = Some(prompt.into());
    machine.agents.profiles.0.insert("worker".into(), profile);
    machine.agents.teams.0.insert(
        "forge".into(),
        toml::from_str(
            "leader = 'reviewer'\nroles = [{ role = 'reviewer', profile = 'worker', owns = ['Review'] }]",
        )
        .unwrap(),
    );
    let mut agent = crate::testkit::agent_state("claude", "seat", jiff::Timestamp::UNIX_EPOCH);
    agent.profile = Some("worker".into());
    agent.team = Some("forge".into());
    agent.role = Some("reviewer".into());

    let (posture, _) = restart_posture(&agent, &[], &workspace.project_root, &machine).unwrap();

    assert_eq!(posture.degraded, None);
    assert_eq!(
        posture.launch.team_prompt,
        Some(crate::harness::team_prompt::TeamPrompt {
            consensus: crate::harness::team_prompt::Consensus::BuiltIn,
            files: Vec::new(),
        })
    );
}

#[test]
fn restart_posture_refuses_undeliverable_team_prompt_layers() {
    let dir = tempfile::tempdir().unwrap();
    let workspace =
        crate::WorkspaceResolver::resolve_under(dir.path(), None, &dir.path().join("rimz-home"))
            .unwrap();
    let mut machine = crate::config::MachineConfig::default();
    machine
        .agents
        .profiles
        .0
        .insert("worker".into(), toml::from_str("agent = 'claude'").unwrap());
    let mut agent = crate::testkit::agent_state("claude", "seat", jiff::Timestamp::UNIX_EPOCH);
    agent.profile = Some("worker".into());
    agent.team = Some("forge".into());
    agent.role = Some("reviewer".into());
    let team = toml::from_str(
        "append-system-prompt-files = ['pipeline.md']\nleader = 'reviewer'\n\
         roles = [{ role = 'reviewer', profile = 'worker', owns = ['Review'] }]",
    )
    .unwrap();
    machine.agents.teams.0.insert("forge".into(), team);
    assert_eq!(
        restart_posture(&agent, &[], &workspace.project_root, &machine)
            .err()
            .map(|reason| reason.to_string()),
        Some(format!(
            "team `forge` sets consensus or a team prompt, but role \
                 `reviewer` (claude) has no base system prompt to compose them onto; give role \
                 reviewer's profile a body or `traits:` or pass `--system-prompt-file`, or write {} \
                 with a nonempty body as the claude harness base \
                 (run `rimz agents validate` if it did not load)",
            crate::disk::paths::agents_home()
                .join("agents/claude.md")
                .display()
        ))
    );
}

#[test]
fn relaunches_of_a_lane_less_row_carry_no_lane_from_its_old_channel_stamp() {
    let mut agent = crate::testkit::agent_state("claude", "old", jiff::Timestamp::UNIX_EPOCH);
    agent.worktree_path = Some("/repo".into());
    agent.channel = Some("design".into());
    let posture = ResumePosture::default();
    let fresh = fresh_launch_request(&agent, restart_cell(&agent, &posture), None).unwrap();
    let relaunch = relaunch_request(
        &agent,
        &posture,
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
        None,
        None,
    );
    assert_eq!(
        [fresh.launch.lane, relaunch.identity.params.lane],
        [None, None]
    );
}

#[test]
fn a_relaunch_pane_states_the_carried_lanes_name_and_none_for_trunk() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let root = workspace.project_root.clone();
    let mut agent = crate::testkit::agent_state("claude", "old", jiff::Timestamp::UNIX_EPOCH);
    agent.worktree_path = Some(root.display().to_string());
    for (stamp, expected) in [
        ("root", None),
        ("main", Some("main")),
        ("design", Some("design")),
    ] {
        agent.lane = Some(crate::worktree::own_lane(&root, &root).adopt(Some(stamp)));
        let request = relaunch_request(
            &agent,
            &ResumePosture::default(),
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
            None,
            None,
        );
        let env = relaunch_identity_env(&workspace, &root, &request);
        assert_eq!(
            env.get("RIMZ_CHANNEL")
                .map(String::as_str)
                .filter(|name| !name.is_empty()),
            expected,
            "{stamp}"
        );
    }
    let foreign = tempfile::tempdir().unwrap();
    agent.lane = Some(crate::worktree::own_lane(&root, foreign.path()));
    let request = relaunch_request(
        &agent,
        &ResumePosture::default(),
        ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
        },
        None,
        None,
    );
    let env = relaunch_identity_env(&workspace, foreign.path(), &request);
    assert_eq!(
        env.get("RIMZ_CHANNEL").filter(|name| !name.is_empty()),
        None,
        "a foreign checkout's own lane pins no channel"
    );
}

#[test]
fn an_in_place_relaunch_carries_the_rows_epoch() {
    let mut agent = crate::testkit::agent_state("claude", "a1", jiff::Timestamp::UNIX_EPOCH);
    let posture = ResumePosture {
        launch: Default::default(),
        degraded: None,
    };
    let epoch = |agent: &AgentState| {
        let action = ExecAction::Resume {
            session_id: "a1".into(),
            extra_args: Vec::new(),
        };
        relaunch_request(agent, &posture, action, None, None)
            .identity
            .params
            .epoch
    };
    assert_eq!(epoch(&agent), None);
    agent.epoch = 2;
    assert_eq!(epoch(&agent), Some(2));
}

#[test]
fn relaunch_and_fresh_launch_preserve_agent_report_to() {
    use crate::agents::{LaunchedBy, ReportTo};

    let mut agent = crate::testkit::agent_state("claude", "a1", jiff::Timestamp::UNIX_EPOCH);
    agent.launched_by = Some(LaunchedBy {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        agent_id: "boss".into(),
    });
    agent.report_to = ReportTo::Nobody;
    let posture = ResumePosture::default();
    let fresh = fresh_launch_request(&agent, restart_cell(&agent, &posture), None).unwrap();
    let relaunch = relaunch_request(
        &agent,
        &posture,
        ExecAction::Resume {
            session_id: "a1".into(),
            extra_args: Vec::new(),
        },
        None,
        None,
    );
    assert_eq!(fresh.launch.report_to, ReportTo::Nobody);
    assert_eq!(relaunch.identity.params.report_to, ReportTo::Nobody);
}

#[test]
fn restart_replays_legacy_record_agent_per_d6() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("rimz-home");
    std::fs::create_dir_all(home.join("agents")).unwrap();
    for (name, body) in [
        ("claude", "---\ndescription: Claude base\n---\nClaude.\n"),
        ("codex", "---\ndescription: Codex base\n---\nCodex.\n"),
        (
            "opencode",
            "---\ndescription: OpenCode base\n---\nOpenCode.\n",
        ),
        (
            "worker",
            "---\ndescription: Worker\nharness: claude\nmodel: opus\neffort: high\ncapabilities: [read]\n---\nWork.\n",
        ),
        (
            "oc_worker",
            "---\ndescription: OC Worker\nharness: opencode\ncapabilities: [read]\n---\nOC work.\n",
        ),
        (
            "astra",
            "---\ndescription: Astra\nharness: codex\nmodel: astra\neffort: low\ncapabilities: [read]\n---\nAstra.\n",
        ),
    ] {
        std::fs::write(home.join(format!("agents/{name}.md")), body).unwrap();
    }
    let workspace = crate::WorkspaceResolver::resolve_under(dir.path(), None, &home).unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
    let mini_args: Vec<String> = crate::agents::find_runtime("opencode-mini")
        .unwrap()
        .variant
        .unwrap()
        .args
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();

    for (
        label,
        kind,
        profile,
        model,
        effort,
        legacy_agent,
        want_mini,
        want_harness,
        want_discard,
    ) in [
        (
            "same-kind variant",
            "opencode",
            "oc_worker",
            "anthropic/claude-sonnet-4-5",
            "high",
            "opencode-mini",
            true,
            Some("opencode-mini"),
            None,
        ),
        (
            "other kind",
            "claude",
            "worker",
            "opus",
            "medium",
            "codex",
            false,
            None,
            Some("codex"),
        ),
        (
            "profile name",
            "codex",
            "worker",
            "sol",
            "high",
            "astra",
            false,
            None,
            Some("astra"),
        ),
    ] {
        let mut agent = crate::testkit::agent_state(kind, "sess-1", jiff::Timestamp::UNIX_EPOCH);
        agent.profile = Some(profile.into());
        agent.record = Some(Box::new(crate::agents::LaunchRecord {
            model: Some(model.into()),
            effort: Some(effort.into()),
            agent: Some(legacy_agent.into()),
            ..Default::default()
        }));
        let (posture, warning) =
            restart_posture(&agent, &[], &workspace.project_root, &machine).unwrap();
        assert!(warning.is_none(), "{label}: {warning:?}");
        assert!(
            posture.degraded.is_none(),
            "{label}: {:?}",
            posture.degraded
        );
        let req = relaunch_request(
            &agent,
            &posture,
            ExecAction::Resume {
                session_id: "sess-1".into(),
                extra_args: Vec::new(),
            },
            None,
            None,
        );
        let ExecAction::Resume { extra_args, .. } = &req.action else {
            panic!("expected resume action");
        };
        assert_eq!(
            extra_args.starts_with(&mini_args),
            want_mini,
            "{label}: {extra_args:?}"
        );
        let rec = req.identity.params.record.as_ref().expect("record");
        assert_eq!(rec.agent, None, "{label}");
        assert_eq!(rec.harness.as_deref(), want_harness, "{label}");
        assert_eq!(rec.model.as_deref(), Some(model), "{label}");
        assert_eq!(rec.effort.as_deref(), Some(effort), "{label}");
        assert_eq!(
            req.discarded_legacy_agent.as_deref(),
            want_discard,
            "{label}"
        );

        // Fresh-restart cell path keeps the converted record and discard notice too.
        let crate::harness::spec::Cell::Agent(cell) = restart_cell(&agent, &posture) else {
            panic!("expected agent cell");
        };
        assert_eq!(
            cell.discarded_legacy_agent.as_deref(),
            want_discard,
            "restart_cell {label}"
        );
        assert_eq!(
            cell.launch
                .record
                .as_ref()
                .and_then(|r| r.harness.as_deref()),
            want_harness,
            "restart_cell {label}"
        );
        assert_eq!(
            cell.launch.record.as_ref().and_then(|r| r.agent.as_deref()),
            None,
            "restart_cell {label}"
        );
    }
}

#[test]
fn restart_degrades_legacy_record_when_profile_cannot_build_alone_on_session_kind() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join("agents")).unwrap();
    for (name, body) in [
        ("claude", "---\ndescription: Claude base\n---\nClaude.\n"),
        ("pi", "---\ndescription: Pi base\n---\nPi.\n"),
        (
            "job",
            "---\ndescription: Pi job without tools\nharness: pi\n---\nJob.\n",
        ),
        (
            "runner",
            "---\ndescription: Claude runner supplying tools\nharness: claude\ntools: [Bash, Read]\n---\nRunner.\n",
        ),
    ] {
        std::fs::write(home.join(format!("agents/{name}.md")), body).unwrap();
    }
    let workspace = crate::WorkspaceResolver::resolve_under(dir.path(), None, &home).unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
    let mut agent =
        crate::testkit::agent_state("claude", "sess-legacy", jiff::Timestamp::UNIX_EPOCH);
    agent.profile = Some("job".into());
    agent.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("opus".into()),
        effort: Some("high".into()),
        agent: Some("runner".into()),
        ..Default::default()
    }));

    let (posture, warning) = restart_posture(&agent, &[], &workspace.project_root, &machine)
        .unwrap_or_else(|err| panic!("legacy restart must degrade rather than refuse: {err}"));
    assert!(
        matches!(posture.degraded, Some(PostureDegrade::Unresolved { .. })),
        "expected Unresolved degrade, got {:?}",
        posture.degraded
    );
    assert_eq!(
        posture.launch.discarded_legacy_agent.as_deref(),
        Some("runner")
    );
    let warning = warning.expect("degraded restart must carry a bare-launch warning");
    assert!(warning.contains("launching as bare claude"), "{warning}");
    let converted = posture
        .launch
        .record
        .as_deref()
        .expect("degraded legacy restart must carry converted record");
    assert_eq!(converted.agent, None);
    assert_eq!(converted.model.as_deref(), Some("opus"));
    assert_eq!(converted.effort.as_deref(), Some("high"));

    let req = relaunch_request(
        &agent,
        &posture,
        ExecAction::Resume {
            session_id: "sess-legacy".into(),
            extra_args: Vec::new(),
        },
        None,
        None,
    );
    let ExecAction::Resume { extra_args, .. } = &req.action else {
        panic!("expected resume action");
    };
    assert_eq!(
        (
            req.identity.params.model.as_deref(),
            req.identity.params.effort.as_deref(),
            extra_args.windows(2).any(|w| w == ["--model", "opus"]),
            extra_args.windows(2).any(|w| w == ["--effort", "high"]),
        ),
        (Some("opus"), Some("high"), true, true),
        "degraded legacy relaunch_request must replay saved model and effort: {extra_args:?}"
    );
    let crate::harness::spec::Cell::Agent(cell) = restart_cell(&agent, &posture) else {
        panic!("expected agent cell");
    };
    assert_eq!(
        (
            cell.launch.model.as_deref(),
            cell.launch.effort.as_deref(),
            cell.args.windows(2).any(|w| w == ["--model", "opus"]),
            cell.args.windows(2).any(|w| w == ["--effort", "high"]),
        ),
        (Some("opus"), Some("high"), true, true),
        "degraded legacy restart_cell must replay saved model and effort: {:?}",
        cell.args
    );
}

#[test]
fn restart_posture_preserves_stamped_auto_approve_for_claude() {
    use crate::agents::PermissionMode::{Auto, AutoApprove};

    let dir = tempfile::tempdir().unwrap();
    let workspace =
        crate::WorkspaceResolver::resolve_under(dir.path(), None, &dir.path().join("rimz-home"))
            .unwrap();
    let machine = crate::config::MachineConfig::default();

    let mut agent = crate::testkit::agent_state("claude", "sess-aa", jiff::Timestamp::UNIX_EPOCH);
    agent.mode = Some(AutoApprove);

    // Covers both `rimz agents restart` and hibernation unload wake (`build_unload_resume_exec`).
    let (posture, _warning) =
        restart_posture(&agent, &[], &workspace.project_root, &machine).expect("restart posture");
    assert_eq!(posture.launch.mode, Some(AutoApprove));
    assert_eq!(
        posture.launch.args,
        crate::agents::find_definition("claude")
            .unwrap()
            .spec()
            .launch
            .permission_args(Auto)
    );

    let req = relaunch_request(
        &agent,
        &posture,
        ExecAction::Resume {
            session_id: "sess-aa".into(),
            extra_args: Vec::new(),
        },
        None,
        None,
    );
    assert_eq!(req.identity.params.mode, Some(AutoApprove));
    let crate::harness::spec::Cell::Agent(cell) = restart_cell(&agent, &posture) else {
        panic!("expected agent cell");
    };
    assert_eq!(cell.launch.mode, Some(AutoApprove));
}

#[test]
fn restart_posture_kind_changed_advises_fresh_launch_with_model() {
    let dir = tempfile::tempdir().unwrap();
    let mut machine = crate::config::MachineConfig::default();
    machine.agents.profiles.0.insert(
        "worker".to_owned(),
        toml::from_str("agent = 'codex'").unwrap(),
    );
    let mut agent =
        crate::testkit::agent_state("claude", "sess-kind-changed", jiff::Timestamp::UNIX_EPOCH);
    agent.profile = Some("worker".into());

    let err = restart_posture(&agent, &[], dir.path(), &machine)
        .expect_err("profile moved to another provider must refuse restart");
    let rendered = err.to_string();
    assert!(
        rendered.contains("profile `worker` now resolves to codex, but this session is claude")
            && rendered.contains(
                "launch it fresh to change providers (rimz agents <profile> --model <model>)"
            )
            && !rendered.contains("--harness"),
        "{rendered}"
    );
}

#[test]
fn restart_posture_settles_effort_with_the_users_model_entries() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("rimz-home");
    std::fs::create_dir_all(home.join("agents")).unwrap();
    for (name, effort) in [("worker", "effort: high\n"), ("plain", "")] {
        std::fs::write(
            home.join(format!("agents/{name}.md")),
            format!("---\ndescription: Work\nmodel: nova\n{effort}---\nWork.\n"),
        )
        .unwrap();
    }
    let workspace = crate::WorkspaceResolver::resolve_under(dir.path(), None, &home).unwrap();
    for (entry, profile, recorded, expected) in [
        ("effort = false", Some("worker"), None, None),
        ("effort = false", None, None, None),
        ("effort = false", None, Some("high"), None),
        ("effort = \"low\"", Some("plain"), None, Some("low")),
        ("max-effort = \"high\"", None, Some("max"), Some("high")),
    ] {
        let machine = crate::config::MachineConfig::parse_text(
            &home.join("config.toml"),
            &format!("[models.claude]\nnova = {{ id = \"claude-nova-6\", {entry} }}\n"),
            &home,
        )
        .unwrap();
        let mut agent = crate::testkit::agent_state("claude", "s1", jiff::Timestamp::UNIX_EPOCH);
        agent.profile = profile.map(str::to_owned);
        agent.record = Some(Box::new(crate::agents::LaunchRecord {
            model: Some("nova".into()),
            effort: recorded.map(str::to_owned),
            ..Default::default()
        }));

        let (posture, warning) =
            restart_posture(&agent, &[], &workspace.project_root, &machine).unwrap();

        let case = format!("{entry} profile={profile:?} recorded={recorded:?}");
        assert_eq!(warning, None, "{case}");
        assert_eq!(posture.launch.effort.as_deref(), expected, "{case}");
        assert_eq!(
            posture
                .launch
                .args
                .iter()
                .skip_while(|arg| *arg != "--effort")
                .nth(1)
                .map(String::as_str),
            expected,
            "{case}: {:?}",
            posture.launch.args
        );
    }
}

#[test]
fn fresh_launch_request_honors_preallocated_seat_id_and_mints_when_absent() {
    let agent = crate::testkit::agent_state("claude", "sess-orig", jiff::Timestamp::UNIX_EPOCH);
    let posture = crate::harness::resume::ResumePosture {
        launch: crate::harness::plan::ResumeLaunchPosture::default(),
        degraded: None,
    };

    let mut prealloc_cell = restart_cell(&agent, &posture);
    if let crate::harness::spec::Cell::Agent(cell) = &mut prealloc_cell {
        cell.seat_id = Some(crate::ids::AgentSessionId::from("molt-prealloc-1"));
    }
    let prealloc_req = fresh_launch_request(&agent, prealloc_cell, None).expect("prealloc request");
    assert_eq!(prealloc_req.agent_id.as_str(), "molt-prealloc-1");

    let late_cell = restart_cell(&agent, &posture);
    let late_req = fresh_launch_request(&agent, late_cell, None).expect("late request");
    assert!(!late_req.agent_id.as_str().is_empty());
    assert_ne!(late_req.agent_id.as_str(), "molt-prealloc-1");
}
