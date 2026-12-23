use super::*;
use crate::agents::AgentStatus;
use crate::harness::run::SupervisedRunRequest;
use crate::harness::seat::{LaunchKnobs, LaunchOverrides};
use crate::ids::{AgentKind, AgentSessionId};
use crate::store::writer::AgentLaunchScope;

/// A Git repository at `repo` with one empty commit on `main`.
fn init_repo(repo: &std::path::Path) {
    std::fs::create_dir(repo).unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec![
            "-c",
            "user.name=RimZ Test",
            "-c",
            "user.email=rimz@example.test",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}

/// A refused launch removes a tree it made under a generated name, which each recheck would
/// make again, and keeps a named one for the user to trust and the recheck to reuse.
#[test]
fn a_refused_launch_discards_only_a_generated_tree() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    init_repo(&repo);
    let config = crate::config::MachineConfig::default();
    let workspace = crate::workspace::WorkspaceResolver::resolve(&repo, None).unwrap();
    for (name, kept) in [("", false), ("named", true)] {
        let launch = crate::worktree::resolve_launch_checkout(
            &workspace,
            &config.agents.worktree,
            Some(name),
            None,
            crate::worktree::LaunchBase::Configured,
        )
        .unwrap();
        assert!(launch.created.is_some(), "{name:?}: {launch:?}");
        checkout::discard_created_tree(&launch, &config.agents.worktree.hooks);
        assert_eq!(
            launch.cwd.exists(),
            kept,
            "{name:?}: {}",
            launch.cwd.display()
        );
    }
}

#[test]
fn explicit_account_keeps_the_tier_provider_and_stamps_every_agent_cell() {
    let root = tempfile::tempdir().unwrap();
    let state = crate::StatePaths::for_project_root(root.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let mut machine = crate::config::MachineConfig {
        accounts: toml::from_str(&format!(
            "[use]\nclaude = 'rimio'\n[claude.rimio]\nhome = {:?}\n",
            root.path().join("claude-rimio"),
        ))
        .unwrap(),
        ..Default::default()
    };
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for (name, fields) in [
        ("claude", ""),
        ("codex", ""),
        ("worker", "harness: claude\ntier: junior\ntools: [Read]\n"),
    ] {
        std::fs::write(
            root.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Probe\n{fields}---\nCraft."),
        )
        .unwrap();
    }
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &crate::agents::account::AccountsCache {
            logins: [(
                "claude@rimio".parse().unwrap(),
                crate::agents::account::ProviderRecord {
                    consecutive_failures: 0,
                    version_probed_at_ms: None,
                    inputs_stamp: None,
                    profile: None,
                    probe_error: None,
                    login: Some(crate::agents::account::RecordedLogin::LoggedOut),
                    probed_at_ms: 1,
                    ok: true,
                    account: None,
                    login_at_ms: None,
                    stamps: Default::default(),
                    live_credentials: Default::default(),
                },
            )]
            .into(),
        },
    )
    .unwrap();
    let effective = crate::config::effective::load(&machine, root.path()).unwrap();
    for (login, kind, model) in [(None, "codex", "sol"), (Some("rimio"), "claude", "sonnet")] {
        let overrides = LaunchOverrides {
            login: login.map(|name| name.parse().unwrap()),
            ..Default::default()
        };
        let finalized = resolve::resolve_finalized_layout(
            None,
            &machine,
            &effective,
            crate::config::effective::ProfileScope::Agents,
            Some("worker,worker+term"),
            None,
            &overrides,
            None,
            None,
            None,
            false,
            Some((&runtime, &state)),
            crate::harness::plan::EmbeddedAdmission::None,
            jiff::Timestamp::now(),
        )
        .unwrap();
        let cells = finalized.resolved.layout.agent_cells().collect::<Vec<_>>();
        assert_eq!(cells.len(), 2);
        for cell in cells {
            assert_eq!(cell.kind.as_str(), kind, "account {login:?}");
            assert_eq!(cell.launch.model.as_deref(), Some(model));
            assert_eq!(
                cell.launch
                    .tier
                    .as_ref()
                    .map(|stamp| (stamp.tier, stamp.model.as_str())),
                Some((crate::config::tiers::ModelTier::Junior, model)),
                "account {login:?}"
            );
            assert_eq!(cell.launch.login, overrides.login);
        }
    }
}

#[test]
fn explicit_account_refuses_mixed_providers_but_stamps_one_provider() {
    let root = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig::default();
    let effective = crate::config::effective::load(&machine, root.path()).unwrap();
    let overrides = LaunchOverrides {
        login: Some("rimio".parse().unwrap()),
        ..Default::default()
    };
    let resolve = |spec| {
        resolve::resolve_finalized_layout(
            None,
            &machine,
            &effective,
            crate::config::effective::ProfileScope::Agents,
            Some(spec),
            None,
            &overrides,
            None,
            None,
            None,
            false,
            None,
            crate::harness::plan::EmbeddedAdmission::None,
            jiff::Timestamp::now(),
        )
    };
    let reason = resolve("claude,codex+term").unwrap_err().to_string();
    assert_eq!(
        reason,
        concat!(
            "--account names one provider's account, but this layout launches claude, codex; ",
            "launch each provider's cells separately, or switch the room with `rimz accounts use`"
        )
    );
    let finalized = resolve("claude,claude+term").unwrap();
    let cells = finalized.resolved.layout.agent_cells().collect::<Vec<_>>();
    assert_eq!(cells.len(), 2);
    assert!(
        cells
            .iter()
            .all(|cell| cell.launch.login == overrides.login)
    );
}

#[test]
fn explicit_account_is_allowed_on_cohort_resume() {
    let overrides = LaunchOverrides {
        login: Some("rimio".parse().unwrap()),
        ..Default::default()
    };
    validate_resume_inputs(&overrides)
        .expect("explicit account must pass cohort resume validation");

    for invalid in [
        LaunchOverrides {
            preset: crate::agents::LaunchPreset {
                system_prompt_file: Some("/prompt".into()),
                ..Default::default()
            },
            ..overrides.clone()
        },
        LaunchOverrides {
            preset: crate::agents::LaunchPreset {
                append_system_prompt_files: vec!["/prompt".into()],
                ..Default::default()
            },
            ..overrides.clone()
        },
        LaunchOverrides {
            passthrough: vec!["--extra".into()],
            ..overrides
        },
    ] {
        assert!(validate_resume_inputs(&invalid).is_err(), "{invalid:?}");
    }
}

#[test]
fn held_checkout_guidance_names_the_board_command() {
    let hold = crate::harness::resume::TeamHold {
        instance: "forge#feature".parse().unwrap(),
        checkout: "/repo/feature".into(),
        reason: crate::harness::resume::TeamHoldReason::BoardStage("Build".into()),
    };
    let (_, release, resume) = team_hold_guidance(&hold);
    assert!(
        release.contains("rimz teams flip 'forge#feature' Done"),
        "{release}"
    );
    assert!(
        resume.contains("rimz teams resume 'forge#feature'"),
        "{resume}"
    );
}

#[test]
fn resume_prompt_is_queued_to_the_leader_before_registration() {
    use crate::harness::plan::CohortSeed;
    use crate::store::message::{DeliveryGate, MessageSender};
    let agent = MessageSender::Agent {
        agent_id: Some(AgentSessionId::from("caller-session")),
        kind: AgentKind::new_unchecked("claude"),
        name: Some("coder".into()),
        profile: None,
        role: None,
        channel: None,
    };
    for (fresh, sender) in [
        (false, MessageSender::Human),
        (true, MessageSender::Human),
        (false, agent.clone()),
        (true, agent),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let id = crate::WorkspaceId::from_project_root(dir.path());
        let store = crate::Store::open(
            crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap(),
            crate::RuntimePaths::under(id, &dir.path().join("runtime")).unwrap(),
        )
        .unwrap();
        let mut leader = test_agent("leader-session");
        leader.name = Some("leader".into());
        leader.launch_id = Some("launch-resumed-leader".into());
        let mut worker = test_agent("worker-session");
        worker.launch_id = Some("launch-resumed-worker".into());
        worker.epoch = 2;
        let seeds = vec![
            CohortSeed::Fresh,
            CohortSeed::Resume(worker.into()),
            if fresh {
                CohortSeed::Fresh
            } else {
                CohortSeed::Resume(leader.into())
            },
        ];
        let identities = vec![
            launch_identity("codex", "worker"),
            launch_identity("codex", "leader"),
        ];
        queue_resume_prompt(
            &store,
            "room",
            &seeds,
            &identities,
            "say hi",
            2,
            sender.clone(),
            sender == MessageSender::Human,
        )
        .unwrap();
        let messages = store.list_messages().unwrap();
        assert_eq!(
            messages.len(),
            1,
            "prompt must be durable before any pane opens"
        );
        let message = &messages[0];
        assert_eq!(message.sender, sender);
        assert_eq!(message.gate, DeliveryGate::Done);
        assert_eq!(message.text, "say hi");
        assert_eq!(message.agent_name.as_deref(), Some("leader"));
        assert_eq!(
            message.agent_id.as_str(),
            if fresh {
                "launch-leader"
            } else {
                "leader-session"
            }
        );
        let returning = |launch: &str, epoch| crate::store::message::ReturningMember {
            launch_id: launch.into(),
            epoch,
        };
        assert_eq!(
            message.team_return,
            match (sender == MessageSender::Human, fresh) {
                (false, _) => Vec::new(),
                (true, fresh) => vec![
                    returning("launch-worker", 0),
                    returning("launch-resumed-worker", 2),
                    returning(
                        if fresh {
                            "launch-leader"
                        } else {
                            "launch-resumed-leader"
                        },
                        0,
                    ),
                ],
            },
            "a team's prompt names every member its return brings back; any other names none"
        );
    }
}

#[test]
fn launch_prompt_enrolls_only_the_prompted_peer_before_registration() {
    let dir = tempfile::tempdir().unwrap();
    let id = crate::WorkspaceId::from_project_root(dir.path());
    let store = crate::Store::open(
        crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap(),
        crate::RuntimePaths::under(id, &dir.path().join("runtime")).unwrap(),
    )
    .unwrap();
    let mut identities = [
        launch_identity("claude", "worker"),
        launch_identity("claude", "leader"),
    ];
    for identity in &mut identities {
        identity.launch.launched_by = Some(Box::new(crate::agents::LaunchedBy {
            kind: AgentKind::new_unchecked("codex"),
            agent_id: "launcher".into(),
        }));
    }
    identities[1].prompt = Some("launch task".into());
    let requests = identities
        .iter()
        .map(|identity| crate::store::writer::AgentLaunchRequest {
            login: crate::store::writer::LaunchLogin::RoomDefault,
            kind: identity.kind.clone(),
            agent_id: identity.agent_id.clone(),
            name: crate::store::writer::AgentLaunchName::Explicit(identity.name.clone()),
            launch: identity.launch.clone(),
            run_id: None,
            prompt: identity.prompt.clone(),
        })
        .collect::<Vec<_>>();
    let batch = store
        .begin_agent_launch_batch(
            &requests,
            AgentLaunchScope {
                session_name: "room".into(),
                cwd: dir.path().to_owned(),
                branch: None,
                description: None,
            },
        )
        .unwrap();
    let (peer, run) =
        prepare_peer_prompt(&store, batch.identities(), dir.path(), ReportTo::Launcher)
            .unwrap()
            .expect("prompt leader owes a report before opening the pane");
    assert_eq!(run.status, crate::store::run::RunStatus::Pending);
    assert_eq!(run.agent_name.as_deref(), Some("leader"));
    assert_eq!(run.peer.as_ref().unwrap().launch_id, identities[1].agent_id);
    assert!(run.agent_id.is_none());
    assert_eq!(crate::harness::run::list(store.paths()).unwrap().len(), 1);
    assert_eq!(
        run.reader, None,
        "an unresolved launcher leaves the reader to the fallback"
    );
    let (_, reused) = prepare_peer_prompt(&store, batch.identities(), dir.path(), ReportTo::Nobody)
        .unwrap()
        .unwrap();
    assert_eq!(
        (&reused.run_id, reused.report_to),
        (&run.run_id, ReportTo::Launcher),
        "a reused open run keeps its recorded policy"
    );
    crate::harness::run::fail_peer_run(&store, &peer, "launch failed").unwrap();
    for identity in &mut identities {
        identity.prompt = None;
    }
    assert!(
        prepare_peer_prompt(&store, &identities, dir.path(), ReportTo::Launcher)
            .unwrap()
            .is_none()
    );
    identities[1].prompt = Some("human task".into());
    identities[1].launch.launched_by = None;
    assert!(
        prepare_peer_prompt(&store, &identities, dir.path(), ReportTo::Launcher)
            .unwrap()
            .is_none()
    );
    assert_eq!(crate::harness::run::list(store.paths()).unwrap().len(), 1);

    let (_, detached) =
        prepare_peer_prompt(&store, batch.identities(), dir.path(), ReportTo::Nobody)
            .unwrap()
            .unwrap();
    assert_eq!(detached.report_to, ReportTo::Nobody);
    assert_eq!(
        crate::harness::run::load(store.paths(), &detached.run_id)
            .unwrap()
            .report_to,
        ReportTo::Nobody
    );
}

#[test]
fn team_tab_focuses_the_leader_pane_past_command_cells() {
    let team = toml::from_str::<crate::config::Team>(
        r#"leader = "planner"
layout = "coder+term,planner"
roles = [{role = "coder", profile = "codex"}, {role = "planner", profile = "claude"}]"#,
    )
    .unwrap();
    let teams = crate::config::TeamsConfig(std::collections::BTreeMap::from([(
        "forge".to_owned(),
        team,
    )]));
    let layout = crate::harness::spec::resolve_team(
        "forge",
        &teams,
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    assert_eq!(team_leader_pane(&layout), 2);
    let inline = crate::harness::spec::parse_layout_spec(
        "codex:coder+term,claude:planner",
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    assert_eq!(team_leader_pane(&inline), 0);
}

#[test]
fn worktree_filter_matches_normalized_agent_paths() {
    let target = crate::utils::path::normalize_path_lexical(Path::new("/repo-worktrees/demo"));
    let mut agent = test_agent("sess-demo");
    agent.worktree_path = Some("/repo/../repo-worktrees/demo".to_owned());

    assert!(agent_matches_worktree_filter(&agent, &target));

    agent.worktree_path = Some("/repo-worktrees/other".to_owned());
    assert!(!agent_matches_worktree_filter(&agent, &target));

    agent.worktree_path = None;
    assert!(!agent_matches_worktree_filter(&agent, &target));
}

#[test]
fn resume_worktree_scope_resolves_named_worktree() {
    let expected = PathBuf::from("/repo-worktrees/restore-living-team");
    let called = std::cell::Cell::new(false);

    let scope = resume_worktree_scope_with(
        Some(" restore-living-team "),
        Path::new("/repo"),
        Path::new("/repo"),
        |name| {
            called.set(true);
            assert_eq!(name, "restore-living-team");
            Ok(expected.clone())
        },
    )
    .expect("named worktree scope");

    assert_eq!(scope, Some(expected));
    assert!(called.get());
}

#[test]
fn resume_named_worktree_uses_the_launch_repo_root() {
    let project_root = PathBuf::from("/rooms/marker");
    let workspace = crate::ResolvedWorkspace {
        workspace_id: crate::WorkspaceId::from_project_root(&project_root),
        project_root: project_root.clone(),
        cwd_project_root: Some(PathBuf::from("/repos/current")),
        root_class: crate::workspace::RootClass::Marker,
        worktree_root: PathBuf::from("/repos/current"),
        worktree_branch: Some("main".to_owned()),
        session_name: "rimz-room".to_owned(),
        mux_hint: None,
    };

    let scope = resume_worktree_scope(
        Some("feat-x"),
        &workspace,
        &crate::config::MachineConfig::default(),
    )
    .expect("named resume scope");

    assert_eq!(
        scope,
        Some(PathBuf::from("/repos/current/../current-worktrees/feat-x"))
    );
}

#[test]
fn resume_worktree_scope_uses_cwd_worktree_when_unnamed() {
    let worktree = Path::new("/repo-worktrees/restore-living-team");

    let scope =
        resume_worktree_scope_with(None, worktree, Path::new("/repo"), |_| -> Result<PathBuf> {
            panic!("unnamed scope must not resolve a worktree name")
        })
        .expect("cwd worktree scope");

    assert_eq!(scope.as_deref(), Some(worktree));
}

#[test]
fn resume_worktree_scope_keeps_repo_root_global_when_unnamed() {
    let scope = resume_worktree_scope_with(
        None,
        Path::new("/repo"),
        Path::new("/repo"),
        |_| -> Result<PathBuf> { panic!("repo-root scope must stay global") },
    )
    .expect("global resume scope");

    assert_eq!(scope, None);
}

#[test]
fn resume_worktree_scope_treats_bare_worktree_flag_as_unnamed() {
    let worktree = Path::new("/repo-worktrees/restore-living-team");

    let scope = resume_worktree_scope_with(
        Some("  "),
        worktree,
        Path::new("/repo"),
        |_| -> Result<PathBuf> { panic!("bare -w must not resolve a generated worktree name") },
    )
    .expect("bare worktree flag scope");

    assert_eq!(scope.as_deref(), Some(worktree));
}

#[test]
fn team_resume_without_rows_names_a_team_launch() {
    for lane in [None, Some("project/forge")] {
        let error = team_resume_error(
            crate::harness::resume::CohortResumeErr::NothingToResume {
                spec: "forge".into(),
            },
            "forge",
            lane,
            &[],
            &[],
            &[],
            &crate::config::TeamsConfig::default(),
            |_| true,
            crate::store::runtime::agent_liveness,
        )
        .to_string();
        let address = lane.map_or_else(|| "forge".to_owned(), |lane| format!("forge#{lane}"));
        assert_eq!(
            error,
            format!("nothing to resume for `{address}`; launch with `rimz teams forge`")
        );
        assert!(
            !error.contains("--continue") && !error.contains("rimz agents"),
            "{error}"
        );
    }
}

#[test]
fn team_resume_lists_other_existing_lanes() {
    let mut member = test_agent("sess-forge");
    member.team = Some("forge".into());
    member.worktree_path = Some("/repo".into());
    crate::testkit::set_trunk(&mut member);
    crate::testkit::set_lane(&mut member, "forge");
    let mut removed = member.clone();
    removed.worktree_path = Some("/removed".into());
    removed.lane = None;
    crate::testkit::set_lane(&mut removed, "removed");
    let error = team_resume_error(
        crate::harness::resume::CohortResumeErr::NothingToResume {
            spec: "forge".into(),
        },
        "forge",
        Some("typo"),
        &[],
        &[],
        &[member.clone(), member, removed],
        &crate::config::TeamsConfig::default(),
        |path| path == Path::new("/repo"),
        crate::store::runtime::agent_liveness,
    )
    .to_string();
    assert!(
        error.starts_with("nothing to resume for `forge#typo`;"),
        "{error}"
    );
    assert!(error.contains("cohorts are in #forge"), "{error}");
    assert!(
        error.contains("`rimz teams resume 'forge#forge'`"),
        "{error}"
    );
    assert!(!error.contains("removed"), "{error}");
    assert!(
        !error.contains("--continue") && !error.contains("rimz agents"),
        "{error}"
    );
}

#[test]
fn team_resume_retries_only_configured_teams_in_the_typed_lane() {
    let mut member = test_agent("sess-other");
    member.team = Some("other".into());
    member.role = Some("coder".into());
    member.channel = Some("feature-team".into());
    member.worktree_path = Some("/repo".into());
    member.ended_at = Some(jiff::Timestamp::UNIX_EPOCH);
    let mut plain = test_agent("sess-plain");
    plain.worktree_path = Some("/repo".into());
    let mut teams = crate::config::TeamsConfig::default();
    teams.0.insert("other".into(), Default::default());
    let mut reviewer = member.clone();
    reviewer.agent_id = "sess-reviewer".into();
    reviewer.role = Some("reviewer".into());
    for lane in [None, Some("feature-team")] {
        let error = team_resume_error(
            crate::harness::resume::CohortResumeErr::NothingToResume {
                spec: "forge".into(),
            },
            "forge",
            lane,
            &[],
            &[plain.clone(), member.clone(), reviewer.clone()],
            &[],
            &teams,
            |_| true,
            crate::store::runtime::agent_liveness,
        )
        .to_string();
        let retry = lane.map_or(
            "`rimz teams resume other`",
            |_| "`rimz teams resume 'other#feature-team'`",
        );
        assert!(error.contains("resumable here: other"), "{error}");
        assert!(!error.contains("other, other"), "{error}");
        assert!(error.contains(retry), "{error}");
        assert!(!error.contains("codex"), "{error}");
        assert!(
            !error.contains("--continue") && !error.contains("rimz agents"),
            "{error}"
        );
    }
}

#[test]
fn team_resume_still_live_names_focus_and_stop_for_the_typed_address() {
    for lane in [None, Some("my repo/forge")] {
        let error = team_resume_error(
            crate::harness::resume::CohortResumeErr::MembersStillLive {
                labels: vec!["@coder".into()],
                checkout: None,
            },
            "forge",
            lane,
            &[],
            &[],
            &[],
            &crate::config::TeamsConfig::default(),
            |_| true,
            crate::store::runtime::agent_liveness,
        )
        .to_string();
        let address = lane.map_or_else(|| "forge".to_owned(), |lane| format!("forge#{lane}"));
        assert!(
            error.starts_with(&format!("cannot resume `{address}`; still live: @coder;")),
            "{error}"
        );
        for verb in ["focus", "stop"] {
            let command = shell_command(["rimz", "teams", verb, &address]);
            assert!(error.contains(&format!("`{command}`")), "{error}");
        }
        assert!(
            !error.contains("--continue") && !error.contains("rimz agents"),
            "{error}"
        );
    }
}

#[test]
fn team_resume_still_live_suggests_fill_only_when_worktree_lane_has_missing_seat() {
    use crate::harness::plan::CohortCell;
    use crate::harness::resume::CohortResumeErr;
    use crate::store::runtime::AgentLiveness;

    let cells = vec![
        CohortCell {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            role: Some("planner".into()),
            profile: None,
        },
        CohortCell {
            kind: crate::ids::AgentKind::new_unchecked("codex"),
            role: Some("coder".into()),
            profile: None,
        },
    ];
    let mut live_planner = test_agent("sess-planner");
    live_planner.kind = crate::ids::AgentKind::new_unchecked("claude");
    live_planner.team = Some("forge".into());
    live_planner.role = Some("planner".into());
    live_planner.worktree_path = Some("/repo-worktrees/partial".into());
    live_planner.lane = Some(crate::ids::Lane::own(
        crate::ids::LaneHome::Worktree,
        "/repo-worktrees/partial",
    ));

    let partial_err = team_resume_error(
        CohortResumeErr::MembersStillLive {
            labels: vec!["@planner".into()],
            checkout: Some(std::path::PathBuf::from("/repo-worktrees/partial")),
        },
        "forge",
        Some("partial"),
        &cells,
        std::slice::from_ref(&live_planner),
        std::slice::from_ref(&live_planner),
        &crate::config::TeamsConfig::default(),
        |_| true,
        |_| AgentLiveness::Live { pid: 1 },
    )
    .to_string();
    assert!(
        partial_err
            .contains("or start the missing seats fresh with `rimz teams launch forge -w partial`"),
        "{partial_err}"
    );

    let mut live_coder = live_planner.clone();
    live_coder.agent_id = "sess-coder".into();
    live_coder.kind = crate::ids::AgentKind::new_unchecked("codex");
    live_coder.role = Some("coder".into());
    let full_err = team_resume_error(
        CohortResumeErr::MembersStillLive {
            labels: vec!["@planner".into(), "@coder".into()],
            checkout: Some(std::path::PathBuf::from("/repo-worktrees/partial")),
        },
        "forge",
        Some("partial"),
        &cells,
        &[live_planner.clone(), live_coder],
        &[],
        &crate::config::TeamsConfig::default(),
        |_| true,
        |_| AgentLiveness::Live { pid: 1 },
    )
    .to_string();
    assert!(
        !full_err.contains("or start the missing seats fresh"),
        "{full_err}"
    );

    let mut trunk_planner = live_planner;
    trunk_planner.worktree_path = Some("/repo".into());
    trunk_planner.lane = Some(crate::ids::Lane::own(crate::ids::LaneHome::Trunk, "/repo"));
    let trunk_err = team_resume_error(
        CohortResumeErr::MembersStillLive {
            labels: vec!["@planner".into()],
            checkout: None,
        },
        "forge",
        None,
        &cells,
        &[trunk_planner],
        &[],
        &crate::config::TeamsConfig::default(),
        |_| true,
        |_| AgentLiveness::Live { pid: 1 },
    )
    .to_string();
    assert!(
        !trunk_err.contains("or start the missing seats fresh"),
        "{trunk_err}"
    );
}

#[test]
fn team_resume_still_live_names_refused_worktree_lane_across_two_lanes() {
    use crate::harness::plan::CohortCell;
    use crate::store::runtime::AgentLiveness;

    let cells = vec![
        CohortCell {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            role: Some("planner".into()),
            profile: None,
        },
        CohortCell {
            kind: crate::ids::AgentKind::new_unchecked("codex"),
            role: Some("coder".into()),
            profile: None,
        },
    ];
    let make_seat = |id: &str, kind: &str, role: &str, worktree: &str, secs: i64| {
        let mut agent = test_agent(id);
        agent.kind = crate::ids::AgentKind::new_unchecked(kind);
        agent.team = Some("forge".into());
        agent.role = Some(role.into());
        agent.worktree_path = Some(format!("/repo-worktrees/{worktree}"));
        agent.lane = Some(crate::ids::Lane::own(
            crate::ids::LaneHome::Worktree,
            format!("/repo-worktrees/{worktree}"),
        ));
        agent.last_activity = jiff::Timestamp::from_second(secs).unwrap();
        agent
    };
    let run_resume = |agents: &[AgentState], liveness: fn(&AgentState) -> AgentLiveness| {
        let err = crate::harness::resume::plan_cohort_resume(
            agents,
            &crate::config::AccountsConfig::default(),
            None,
            liveness,
            &cells,
            Some("forge"),
            |_| true,
            |_| true,
        )
        .unwrap_err();
        team_resume_error(
            err,
            "forge",
            None,
            &cells,
            agents,
            agents,
            &crate::config::TeamsConfig::default(),
            |_| true,
            liveness,
        )
        .to_string()
    };

    let crashed_alpha = make_seat("alpha-crashed", "claude", "planner", "alpha", 100);
    let live_beta = make_seat("beta-live", "claude", "planner", "beta", 200);
    let crashed_err = run_resume(&[crashed_alpha, live_beta], |agent| {
        if agent.agent_id.as_str() == "alpha-crashed" {
            AgentLiveness::Dead
        } else {
            AgentLiveness::Live { pid: 1 }
        }
    });
    assert!(
        crashed_err.contains("`rimz teams launch forge -w beta`")
            && !crashed_err.contains("-w alpha"),
        "crashed seat in alpha must not steer fill hint away from live beta: {crashed_err}"
    );

    let older_alpha_planner = make_seat("alpha-planner", "claude", "planner", "alpha", 100);
    let older_alpha_coder = make_seat("alpha-coder", "codex", "coder", "alpha", 100);
    let newer_beta_planner = make_seat("beta-planner", "claude", "planner", "beta", 200);
    let beta_partial_err = run_resume(
        &[older_alpha_planner, older_alpha_coder, newer_beta_planner],
        |_| AgentLiveness::Live { pid: 1 },
    );
    assert!(
        beta_partial_err.contains("`rimz teams launch forge -w beta`")
            && !beta_partial_err.contains("-w alpha"),
        "older full alpha with newer partly live beta must name beta: {beta_partial_err}"
    );

    let older_alpha_partial = make_seat("alpha-planner", "claude", "planner", "alpha", 100);
    let newer_beta_planner = make_seat("beta-planner", "claude", "planner", "beta", 200);
    let newer_beta_coder = make_seat("beta-coder", "codex", "coder", "beta", 200);
    let beta_full_err = run_resume(
        &[older_alpha_partial, newer_beta_planner, newer_beta_coder],
        |_| AgentLiveness::Live { pid: 1 },
    );
    assert!(
        !beta_full_err.contains("or start the missing seats fresh"),
        "older partly live alpha with newer full beta must not suggest filling alpha: {beta_full_err}"
    );
}

#[test]
fn team_resume_keeps_account_refusals() {
    let error = team_resume_error(
        crate::harness::resume::CohortResumeErr::Login(
            crate::harness::resume::RelaunchLoginErr::Account {
                message: "unknown claude account `work`".into(),
            },
        ),
        "forge",
        Some("review"),
        &[],
        &[],
        &[],
        &crate::config::TeamsConfig::default(),
        |_| true,
        crate::store::runtime::agent_liveness,
    );
    assert_eq!(error.to_string(), "unknown claude account `work`");
}

#[test]
fn team_resume_lists_a_board_held_trunk_cohort_as_root() {
    let root = tempfile::tempdir().unwrap();
    let board = root.path().join(".rimz/team/blackboard.md");
    std::fs::create_dir_all(board.parent().unwrap()).unwrap();
    std::fs::write(&board, "Stage: Plan").unwrap();
    let mut held = test_agent("launch_unregistered");
    held.team = Some("forge".into());
    held.worktree_path = Some(root.path().display().to_string());
    crate::testkit::set_trunk(&mut held);
    let error = team_resume_error(
        crate::harness::resume::CohortResumeErr::NothingToResume {
            spec: "forge".into(),
        },
        "forge",
        Some("typo"),
        &[],
        &[],
        &[held],
        &crate::config::TeamsConfig::default(),
        |_| true,
        |_| crate::store::runtime::AgentLiveness::Unknown,
    )
    .to_string();
    assert!(error.contains("cohorts are in #root"), "{error}");
}

#[test]
fn team_resume_does_not_suggest_covered_provisional_or_live_lanes() {
    use crate::store::runtime::AgentLiveness;

    let mut closed = test_agent("closed");
    closed.team = Some("forge".into());
    closed.channel = Some("feature-team".into());
    closed.worktree_path = Some("/repo".into());
    closed.ended_at = Some(jiff::Timestamp::UNIX_EPOCH);
    let provisional = AgentState {
        agent_id: "launch_unregistered".into(),
        ..closed.clone()
    };
    let live = AgentState {
        agent_id: "live".into(),
        ended_at: None,
        ..closed.clone()
    };
    let failures = [
        (
            "typed lane's own rows",
            Some("feature/team"),
            vec![closed.clone()],
            vec![closed.clone()],
        ),
        (
            "room scope already covered every lane",
            None,
            vec![closed.clone()],
            vec![closed.clone()],
        ),
        (
            "provisional-only lane",
            Some("typo"),
            vec![],
            vec![provisional],
        ),
        (
            "live lane also has an old ended member",
            Some("typo"),
            vec![],
            vec![closed, live],
        ),
    ]
    .into_iter()
    .filter_map(|(label, lane, agents, room_agents)| {
        let error = team_resume_error(
            crate::harness::resume::CohortResumeErr::NothingToResume {
                spec: "forge".into(),
            },
            "forge",
            lane,
            &[],
            &agents,
            &room_agents,
            &Default::default(),
            |_| true,
            |agent| match agent.agent_id.as_str() {
                "live" => AgentLiveness::Live { pid: 1 },
                _ => AgentLiveness::Unknown,
            },
        )
        .to_string();
        let address = lane.map_or_else(|| "forge".to_owned(), |lane| format!("forge#{lane}"));
        let expected = format!("nothing to resume for `{address}`; launch with `rimz teams forge`");
        (error != expected).then_some((label, error))
    })
    .collect::<Vec<_>>();
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn agents_resume_refusal_wording_stays_in_the_agents_scene() {
    use crate::harness::resume::CohortResumeErr;
    for (err, expected) in [
        (
            CohortResumeErr::NothingToResume {
                spec: "claude".into(),
            },
            "nothing to resume for `claude` in worktree `review`; launch without `--continue`",
        ),
        (
            CohortResumeErr::MembersStillLive {
                labels: vec!["@coder".into()],
                checkout: None,
            },
            "cannot resume `claude` in worktree `review`; still live: @coder; close them first or drop `--continue`",
        ),
        (
            CohortResumeErr::SessionNotResumable {
                label: "@coder".into(),
            },
            "cannot continue `claude` in worktree `review`; @coder has no resumable session; use `rimz agents claude --resume` to choose a provider session, or `rimz agents claude` to launch fresh",
        ),
        (
            CohortResumeErr::MultipleAccountKinds {
                kinds: vec![
                    crate::ids::AgentKind::new_unchecked("claude"),
                    crate::ids::AgentKind::new_unchecked("codex"),
                ],
            },
            "--account names one provider's account, but this layout launches claude, codex; launch each provider's cells separately, or switch the room with `rimz accounts use`",
        ),
    ] {
        assert_eq!(
            cohort_resume_error(err, "claude", Some("review"), &[], &Default::default())
                .to_string(),
            expected
        );
    }
}

#[test]
fn foreign_namespace_cohort_resume_errors_fail_closed_without_suggesting_stop() {
    use crate::harness::resume::CohortResumeErr;

    let team_err = team_resume_error(
        CohortResumeErr::MembersForeignNamespace {
            labels: vec!["@coder".into()],
        },
        "forge",
        Some("review"),
        &[],
        &[],
        &[],
        &crate::config::TeamsConfig::default(),
        |_| true,
        crate::store::runtime::agent_liveness,
    )
    .to_string();
    assert!(
        team_err.contains("private PID namespace")
            && team_err.contains("@coder")
            && team_err.contains("host room"),
        "{team_err}"
    );
    assert!(
        !team_err.contains("rimz teams stop"),
        "foreign-ns refusal must not suggest stop from inside a private PID namespace: {team_err}"
    );

    let cohort_err = cohort_resume_error(
        CohortResumeErr::MembersForeignNamespace {
            labels: vec!["@coder".into()],
        },
        "claude",
        Some("review"),
        &[],
        &Default::default(),
    )
    .to_string();
    assert!(
        cohort_err.contains("private PID namespace")
            && cohort_err.contains("@coder")
            && cohort_err.contains("host room"),
        "{cohort_err}"
    );
    assert!(!cohort_err.contains("rimz agents stop"), "{cohort_err}");
}

fn test_agent(id: &str) -> AgentState {
    crate::testkit::agent_state("codex", id, jiff::Timestamp::UNIX_EPOCH)
}
fn launch_identity(kind: &str, name: &str) -> AgentLaunchIdentity {
    AgentLaunchIdentity {
        launch_id: None,
        kind: AgentKind::new_unchecked(kind),
        agent_id: AgentSessionId::from(format!("launch-{name}")),
        name: name.to_owned(),
        name_explicit: false,
        launch: crate::agents::LaunchParams::default(),
        run_id: None,
        prompt: None,
    }
}

#[test]
fn unsupported_adapter_keeps_subagent_reminder_in_user_prompt() {
    let request = supervised_request("amp", true);
    let adapter = crate::agents::find_definition("amp").unwrap();
    let prompt = resolve::supervised_prompt(&request, adapter, &agent_cell("amp"));
    assert_eq!(
        prompt,
        format!(
            "amp\n\n{}",
            crate::harness::launch_reminders::subagent_reminder()
        )
    );

    let ordinary = supervised_request("amp", false);
    assert_eq!(
        resolve::supervised_prompt(&ordinary, adapter, &agent_cell("amp")),
        "amp"
    );
}

#[test]
fn native_system_text_adapters_keep_subagent_reminder_out_of_user_prompt() {
    for kind in ["claude", "codex"] {
        let request = supervised_request(kind, true);
        let adapter = crate::agents::find_definition(kind).unwrap();

        assert_eq!(
            resolve::supervised_prompt(&request, adapter, &agent_cell(kind)),
            kind
        );
    }
}

#[test]
fn agent_file_adapters_keep_subagent_reminder_out_of_user_prompt_only_with_prompt_sources() {
    let request = supervised_request("agy", true);
    let adapter = crate::agents::find_definition("antigravity").unwrap();
    let mut cell = agent_cell("antigravity");
    assert_eq!(
        resolve::supervised_prompt(&request, adapter, &cell),
        format!(
            "agy\n\n{}",
            crate::harness::launch_reminders::subagent_reminder()
        )
    );

    let schema = crate::harness::block::Schema::parse("object").unwrap();
    let section = crate::harness::launch_reminders::answer_section(&schema);
    let in_prompt = format!(
        "agy\n\n{}",
        crate::harness::launch_reminders::section_reminder(&section)
    );
    assert!(
        in_prompt.contains("the `submit` tool") && in_prompt.contains("`rimz submit '<answer>'`"),
        "prompt fallback names the tool first and the command as fallback: {in_prompt}"
    );
    assert!(
        in_prompt.find("`submit`") < in_prompt.find("`rimz submit"),
        "tool comes before command fallback: {in_prompt}"
    );
    let call = crate::harness::call::CallSpec {
        stay: crate::harness::block::Stay::TurnEnd,
        schema: Some(schema),
        timeout: None,
    };
    assert_eq!(
        resolve::call_prompt("agy".to_owned(), &call, adapter, &cell),
        in_prompt,
        "a launch with no channel for its reminder carries its section in the prompt"
    );
    let retry = crate::harness::prompt_compose::retry_prompt(&in_prompt, Some("compiler failure"));
    assert_eq!(
        resolve::call_prompt(retry.clone(), &call, adapter, &cell),
        retry,
        "a retry's prompt, built on the first, carries the section once"
    );

    cell.system_prompt_file = Some(crate::config::PromptSource::Text {
        origin: "antigravity.md".into(),
        text: "Base.".to_owned(),
    });
    assert_eq!(resolve::supervised_prompt(&request, adapter, &cell), "agy");
    assert_eq!(
        resolve::call_prompt("agy".to_owned(), &call, adapter, &cell),
        "agy"
    );
}

fn agent_cell(kind: &str) -> crate::harness::spec::AgentCell {
    let crate::harness::spec::Cell::Agent(cell) =
        crate::harness::spec::Cell::agent(AgentKind::new_unchecked(kind))
    else {
        unreachable!("Cell::agent builds an agent cell");
    };
    cell
}

fn supervised_request(prompt: &str, subagent: bool) -> SupervisedRunRequest {
    SupervisedRunRequest {
        seat: crate::harness::seat::SeatRequest::for_profile("codex"),
        call: None,
        team_seat_alone: false,
        prompt: prompt.to_owned(),
        description: None,
        worktree: None,
        from_trunk: false,
        existing: false,
        cwd: None,
        add_dirs: Vec::new(),
        empty_dir: false,
        channel: None,
        name: None,
        background: false,
        self_cleanup_on_completion: false,
        subagent,
        subagent_profile: false,
        force_new_tab: false,
        agent_shell_persistence: crate::harness::launch::AgentShellPersistence::Room,
        system_prompt_file: None,
        append_system_prompt_files: Vec::new(),
        warn: None,
        grace: None,
        keep: false,
        report: None,
        report_to: ReportTo::Launcher,
        retries: 0,
        verify: None,
        max_attempts: None,
        loop_task: None,
        loop_fire: None,
        loop_booked_by: Vec::new(),
        loop_booked_tier: None,
        loop_on: None,
        workflow_step: None,
        reminder_section: None,
        passthrough: Vec::new(),
        managed_launch: crate::agents::ManagedLaunchState::PendingResolution,
    }
}

#[test]
fn launch_worktree_admission_refuses_root_before_any_work() {
    let project_root = PathBuf::from("/rooms/absent");
    let workspace = crate::ResolvedWorkspace {
        workspace_id: crate::WorkspaceId::from_project_root(&project_root),
        project_root: project_root.clone(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Marker,
        worktree_root: project_root,
        worktree_branch: Some("main".to_owned()),
        session_name: "rimz-room".to_owned(),
        mux_hint: None,
    };
    let config = crate::config::WorktreeConfig::default();

    let err =
        crate::harness::lanes::admit_launch_worktree_name(&workspace, &config, &[], Some("root"))
            .expect_err("root is trunk's lane");

    assert_eq!(
        err.to_string(),
        "`root` is the project checkout's lane; pick another worktree name"
    );
    crate::harness::lanes::admit_launch_worktree_name(&workspace, &config, &[], Some("main"))
        .expect("main is an ordinary worktree name");
    crate::harness::lanes::admit_launch_worktree_name(&workspace, &config, &[], Some("docs"))
        .expect("another name");
}

#[test]
fn check_cell_copies_seat_consensus_skill_marker_to_host_preflight() {
    if std::env::var_os("RIMZ_TEST_CHECK_CELL_SEAT_SKILL").is_none() {
        let home = tempfile::tempdir().unwrap();
        let claude_dir = home.path().join(".claude");
        let rimz_dir = home.path().join(".rimz");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "launcher::tests::check_cell_copies_seat_consensus_skill_marker_to_host_preflight",
                "--nocapture",
            ])
            .env("HOME", home.path())
            .env("CLAUDE_CONFIG_DIR", &claude_dir)
            .env("RIMZ_HOME", &rimz_dir)
            .env("RIMZ_AGENTS_HOME", &rimz_dir)
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_dir)
            .env("RIMZ_TEST_CHECK_CELL_SEAT_SKILL", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    struct AcceptAll;
    impl Interaction for AcceptAll {
        fn cross_repo(&mut self, _: &crate::ResolvedWorkspace) -> anyhow::Result<bool> {
            Ok(true)
        }
        fn unmanaged_checkout(&mut self, _: &str, _: &std::path::Path) -> anyhow::Result<bool> {
            Ok(true)
        }
        fn notice(&mut self, _: Notice<'_>) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let claude_dir = PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap());
    let work_skill = claude_dir.join("skills/work");
    std::fs::create_dir_all(&work_skill).unwrap();
    std::fs::write(
        work_skill.join("SKILL.md"),
        "---\nname: work\ndescription: Work.\n---\nWork.\n",
    )
    .unwrap();
    let adapter = crate::agents::find_definition("claude").unwrap();
    adapter
        .install_hooks(
            &crate::agents::ambient_env(),
            crate::agents::HookInstallOptions::default(),
        )
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    init_repo(&repo);
    let workspace = crate::workspace::WorkspaceResolver::resolve(&repo, None).unwrap();
    let state = crate::StatePaths::for_project_root(&repo).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();

    let mut cell = agent_cell("claude");
    cell.skills = Some(vec![
        "work".parse().unwrap(),
        "rimz-message".parse().unwrap(),
    ]);
    cell.seat_consensus_skill = true;

    let machine = crate::config::MachineConfig::default();
    let default_login =
        crate::agents::ProviderLogin::default_for(AgentKind::new_unchecked("claude"));
    let mut checked_folder_trust = HashSet::new();
    let mut noticed_hook_trust = HashSet::new();
    let mut interaction = AcceptAll;
    check_cell(
        &workspace,
        &runtime,
        &cell,
        &default_login,
        &machine.accounts,
        crate::config::Isolation::Host,
        CellStart::Launch(None),
        &mut checked_folder_trust,
        &mut noticed_hook_trust,
        |_| "rimz hooks trust claude".to_owned(),
        None,
        None,
        None,
        crate::harness::launch::PreflightCheckout::Cwd,
        &mut interaction,
    )
    .unwrap_or_else(|err| {
        panic!("check_cell must carry seat_consensus_skill into preflight: {err}")
    });

    cell.seat_consensus_skill = false;
    let err = check_cell(
        &workspace,
        &runtime,
        &cell,
        &default_login,
        &machine.accounts,
        crate::config::Isolation::Host,
        CellStart::Launch(None),
        &mut checked_folder_trust,
        &mut noticed_hook_trust,
        |_| "rimz hooks trust claude".to_owned(),
        None,
        None,
        None,
        crate::harness::launch::PreflightCheckout::Cwd,
        &mut interaction,
    )
    .expect_err("author-written missing rimz-message must refuse in check_cell");
    assert!(
        err.to_string().contains("unknown skill 'rimz-message'"),
        "unexpected error: {err:#}"
    );

    std::fs::create_dir_all(repo.join(".rimz")).unwrap();
    std::fs::write(
        repo.join(".rimz/config.toml"),
        "[accounts]\nclaude = \"work\"\n",
    )
    .unwrap();
    let plain = agent_cell("claude");
    assert!(
        seat_resolver::replay_cell_login(
            &plain.kind,
            None,
            &state,
            &workspace.project_root,
            &machine,
        )
        .is_err(),
        "RoomDefault must fail when the room's project account selection is untrusted"
    );
    let pinned_login = seat_resolver::replay_cell_login(
        &plain.kind,
        Some(&crate::ids::LoginName::default()),
        &state,
        &workspace.project_root,
        &machine,
    )
    .expect("Pinned(default) must resolve default without reading room_accounts");
    assert!(pinned_login.is_default(), "{}", pinned_login.name());
    check_cell(
        &workspace,
        &runtime,
        &plain,
        &pinned_login,
        &machine.accounts,
        crate::config::Isolation::Host,
        CellStart::Launch(None),
        &mut checked_folder_trust,
        &mut noticed_hook_trust,
        |_| "rimz hooks trust claude".to_owned(),
        None,
        None,
        None,
        crate::harness::launch::PreflightCheckout::Cwd,
        &mut interaction,
    )
    .expect("check_cell with pinned default login must succeed");
}

#[test]
fn one_chain_rule_and_tier_fallback_through_direct_entry() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("subagents")).unwrap();
    for (rel, content) in [
        (
            "agents/claude.md",
            "---\ndescription: Claude base\n---\nClaude house.",
        ),
        (
            "agents/codex.md",
            "---\ndescription: Codex base\n---\nCodex house.",
        ),
        (
            "agents/antigravity.md",
            "---\ndescription: Antigravity base\n---\nAntigravity house.",
        ),
        (
            "agents/sol.md",
            "---\ndescription: Sol\nharness: codex\nmodel: sol\neffort: low\n\
             tools: [Bash, Read]\n---\nSol craft.",
        ),
        (
            "agents/astra.md",
            "---\ndescription: Astra\nharness: codex\nmodel: astra\neffort: low\n\
             mode: plan\ntools: [Bash, Read]\n---\nAstra craft.",
        ),
        (
            "agents/reviewer.md",
            "---\ndescription: Reviewer\nharness: claude\nmodel: opus\neffort: high\n\
             tools: [Read, Grep]\n---\nReviewer craft.",
        ),
        (
            "agents/reviewer_direct_sol.md",
            "---\ndescription: Reviewer on sol\nextends: sol\neffort: high\n\
             tools: [Read, Grep]\n---\nReviewer craft.",
        ),
        (
            "agents/tiered.md",
            "---\ndescription: Tiered\nharness: claude\ntier: senior\n\
             tools: [Bash, Read]\n---\nTiered craft.",
        ),
        (
            "subagents/advisor.md",
            "---\ndescription: Advisor\nharness: antigravity\nmodel: neon\neffort: high\n\
             tools: [Read, Grep]\n---\nAdvisor craft.",
        ),
        (
            "subagents/finder.md",
            "---\ndescription: Finder\nharness: codex\nmodel: astra\neffort: low\n\
             tools: [Read, Grep]\n---\nFinder craft.",
        ),
    ] {
        std::fs::write(root.path().join(rel), content).unwrap();
    }
    let mut machine = crate::config::MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    machine.subagents.profiles = definitions.subagent_profiles;
    let effective =
        crate::config::effective::load_with_roots(&machine, root.path(), root.path()).unwrap();

    // Direct entry with `--harness codex --model sol` matches `reviewer_direct_sol`'s
    // kind/model/base, while `--harness codex` alone refuses `reviewer`'s `model: opus`.
    let codex = crate::agents::resolve_harness("codex").unwrap();
    let refused = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        crate::config::effective::ProfileScope::Agents,
        Some("reviewer"),
        None,
        &LaunchOverrides {
            harness: Some(codex),
            ..Default::default()
        },
        None,
        None,
        None,
        true,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect_err("reviewer --harness codex without --model must refuse");
    assert!(
        refused
            .to_string()
            .contains("Agent profile `reviewer` runs `opus`, a Claude model")
            && refused
                .to_string()
                .contains("`harness` alone does not change the model"),
        "{refused}"
    );

    let via_flag = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        crate::config::effective::ProfileScope::Agents,
        Some("reviewer"),
        None,
        &LaunchOverrides {
            harness: Some(codex),
            preset: crate::agents::LaunchPreset {
                model: Some("sol".into()),
                ..Default::default()
            },
            ..Default::default()
        },
        None,
        None,
        None,
        true,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect("reviewer --harness codex --model sol");
    let direct = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        crate::config::effective::ProfileScope::Agents,
        Some("reviewer_direct_sol"),
        None,
        &LaunchOverrides::default(),
        None,
        None,
        None,
        true,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect("reviewer_direct_sol");
    let flag_cell = via_flag.resolved.layout.agent_cells().next().unwrap();
    let direct_cell = direct.resolved.layout.agent_cells().next().unwrap();
    assert_eq!(flag_cell.kind.as_str(), "codex");
    assert_eq!(flag_cell.launch.model.as_deref(), Some("sol"));
    assert_eq!(flag_cell.launch.effort.as_deref(), Some("high"));
    assert_eq!(flag_cell.launch.effort, direct_cell.launch.effort);
    assert_eq!(flag_cell.system_prompt_file, direct_cell.system_prompt_file);
    assert!(
        flag_cell
            .system_prompt_file
            .as_ref()
            .unwrap()
            .origin()
            .ends_with("agents/codex.md")
    );
    assert_eq!(
        flag_cell.launch.record.as_ref().unwrap().harness.as_deref(),
        Some("codex")
    );
    assert_eq!(flag_cell.launch.record.as_ref().unwrap().agent, None);

    // Subagent scope at direct entry (--subagent-profile): advisor --harness codex --model astra
    // and finder --model neon.
    let sub_flag = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        crate::config::effective::ProfileScope::Subagents,
        Some("advisor"),
        None,
        &LaunchOverrides {
            harness: Some(codex),
            preset: crate::agents::LaunchPreset {
                model: Some("astra".into()),
                ..Default::default()
            },
            ..Default::default()
        },
        None,
        None,
        None,
        true,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect("advisor --subagent-profile --harness codex --model astra");
    let sub_cell = sub_flag.resolved.layout.agent_cells().next().unwrap();
    assert_eq!(sub_cell.kind.as_str(), "codex");
    assert_eq!(sub_cell.launch.model.as_deref(), Some("astra"));
    assert_eq!(sub_cell.launch.effort.as_deref(), Some("high"));
    assert_eq!(
        sub_cell.launch.record.as_ref().unwrap().harness.as_deref(),
        Some("codex")
    );
    assert_eq!(sub_cell.launch.record.as_ref().unwrap().agent, None);

    let finder_neon = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        crate::config::effective::ProfileScope::Subagents,
        Some("finder"),
        None,
        &LaunchOverrides {
            preset: crate::agents::LaunchPreset {
                model: Some("neon".into()),
                ..Default::default()
            },
            ..Default::default()
        },
        None,
        None,
        None,
        true,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect("finder --subagent-profile --model neon");
    let finder_cell = finder_neon.resolved.layout.agent_cells().next().unwrap();
    assert_eq!(finder_cell.kind.as_str(), "antigravity");
    assert_eq!(finder_cell.launch.model.as_deref(), Some("neon"));
    assert_eq!(finder_cell.launch.effort.as_deref(), Some("low"));

    // Pinned tier fallback under `--harness codex` when codex is unavailable stays on codex's
    // first buildable eligible entry (D1), never crossing to claude.
    let fallback = crate::config::Selection::new(&machine.tiers)
        .harness(Some(codex))
        .tier(Some(crate::config::tiers::ModelTier::Senior))
        .availability(|kind, _| {
            (kind == "codex").then_some(crate::agents::TierSkipReason::LoggedOut)
        });
    let resolved_fb = crate::harness::plan::resolve_launch(
        &effective,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some("tiered"),
        &fallback,
        crate::harness::plan::EmbeddedAdmission::None,
    )
    .expect("pinned tier fallback under codex");
    let fb_cell = resolved_fb.layout.agent_cells().next().unwrap();
    assert_eq!(fb_cell.kind.as_str(), "codex");
    assert!(fb_cell.launch.tier.is_some());
    assert!(
        fb_cell
            .system_prompt_file
            .as_ref()
            .unwrap()
            .origin()
            .ends_with("agents/codex.md")
    );
}

#[test]
fn bare_kind_with_harness_and_routing_keeps_profile_lines_and_tuning_sources() {
    use crate::config::effective::ProfileScope;
    use crate::harness::spec::TuningSource;

    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(project.join(".rimz")).unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("subagents")).unwrap();
    for (rel, content) in [
        (
            "agents/claude.md",
            "---\ndescription: Claude base\ntools: [Read]\neffort: medium\n---\nClaude house.",
        ),
        (
            "agents/codex.md",
            "---\ndescription: Codex base\ntools: [Read]\neffort: low\nfast: off\n---\nCodex house.",
        ),
        (
            "agents/lead.md",
            "---\ndescription: Lead\nharness: claude\nmodel: opus\neffort: high\ntools: [Read]\n---\nLead craft.",
        ),
        (
            "subagents/advisor.md",
            "---\ndescription: Advisor\nharness: codex\ntools: [Read]\n---\nAdvisor craft.",
        ),
    ] {
        std::fs::write(root.path().join(rel), content).unwrap();
    }
    std::fs::write(
        root.path().join("config.toml"),
        "[tiers]\nintern = ['luna', 'haiku']\njunior = ['sol', 'sonnet']\n\
         senior = ['opus', 'astra']\nprincipal = ['fable']\n",
    )
    .unwrap();
    std::fs::create_dir_all(project.join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(project.join(".rimz/subagents")).unwrap();
    std::fs::write(
        project.join(".rimz/agents/tl.md"),
        "---\ndescription: Tl\nharness: claude\neffort: high\n---\nTl craft.\n",
    )
    .unwrap();
    std::fs::write(
        project.join(".rimz/subagents/tsub.md"),
        "---\ndescription: Tsub\nharness: claude\neffort: high\n---\nTsub craft.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(&project, root.path()).unwrap();

    let machine = crate::config::MachineConfig::parse_text(
        &root.path().join("config.toml"),
        &std::fs::read_to_string(root.path().join("config.toml")).unwrap(),
        root.path(),
    )
    .unwrap();
    let effective = crate::config::effective::load_with_roots(&machine, &project, root.path())
        .expect("effective config");
    let codex = crate::agents::resolve_harness("codex").unwrap();

    // Harness-base L under `--harness codex` with `--tier`: takes codex's eligible row and codex
    // harness base lines, with chain [claude, codex].
    let bare_tier = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        ProfileScope::Agents,
        Some("claude"),
        None,
        &LaunchOverrides {
            harness: Some(codex),
            tier: Some(crate::config::tiers::ModelTier::Senior),
            ..Default::default()
        },
        None,
        None,
        None,
        true,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect("claude --harness codex --tier senior");
    let cell = bare_tier.resolved.layout.agent_cells().next().unwrap();
    assert_eq!(cell.kind.as_str(), "codex");
    assert_eq!(cell.launch.model.as_deref(), Some("astra"));
    assert_eq!(cell.launch.effort.as_deref(), Some("low"));
    assert_eq!(
        cell.tuning.effort,
        Some(TuningSource::KindBase(AgentKind::new_unchecked("codex")))
    );
    assert_eq!(cell.launch.fast, Some(false));
    assert_eq!(
        crate::harness::spec::explain_profile_chain(
            "claude",
            cell.kind.as_str(),
            false,
            &effective.profiles,
            None,
        ),
        vec!["claude", "codex"]
    );

    // Markdown L under `--harness codex` with `--tier` and `--model`: keeps L's own effort and
    // craft.
    for (label, overrides) in [
        (
            "lead --harness codex --tier senior",
            LaunchOverrides {
                harness: Some(codex),
                tier: Some(crate::config::tiers::ModelTier::Senior),
                ..Default::default()
            },
        ),
        (
            "lead --harness codex --model astra",
            LaunchOverrides {
                harness: Some(codex),
                preset: crate::agents::LaunchPreset {
                    model: Some("astra".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        ),
    ] {
        let finalized = resolve::resolve_finalized_layout(
            None,
            &machine,
            &effective,
            ProfileScope::Agents,
            Some("lead"),
            None,
            &overrides,
            None,
            None,
            None,
            true,
            None,
            crate::harness::plan::EmbeddedAdmission::None,
            jiff::Timestamp::now(),
        )
        .expect(label);
        let cell = finalized.resolved.layout.agent_cells().next().unwrap();
        assert_eq!(cell.kind.as_str(), "codex", "{label}");
        assert_eq!(cell.launch.model.as_deref(), Some("astra"), "{label}");
        assert_eq!(cell.launch.effort.as_deref(), Some("high"), "{label}");
        assert_eq!(
            cell.tuning.effort,
            Some(TuningSource::Profile("lead".into())),
            "{label}"
        );
    }

    // Project TOML L and subagent under `--harness codex --model sol`.
    let tl_under_codex = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        ProfileScope::Agents,
        Some("tl"),
        None,
        &LaunchOverrides {
            harness: Some(codex),
            preset: crate::agents::LaunchPreset {
                model: Some("sol".into()),
                ..Default::default()
            },
            ..Default::default()
        },
        None,
        None,
        None,
        true,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect("tl --harness codex --model sol");
    let tl_cell = tl_under_codex.resolved.layout.agent_cells().next().unwrap();
    assert_eq!(tl_cell.kind.as_str(), "codex");
    assert_eq!(tl_cell.launch.model.as_deref(), Some("sol"));
    assert_eq!(tl_cell.launch.effort.as_deref(), Some("high"));

    let tsub_under_codex = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        ProfileScope::Subagents,
        Some("tsub"),
        None,
        &LaunchOverrides {
            harness: Some(codex),
            preset: crate::agents::LaunchPreset {
                model: Some("sol".into()),
                ..Default::default()
            },
            ..Default::default()
        },
        None,
        None,
        None,
        true,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect("tsub --subagent-profile --harness codex --model sol");
    let tsub_cell = tsub_under_codex
        .resolved
        .layout
        .agent_cells()
        .next()
        .unwrap();
    assert_eq!(tsub_cell.kind.as_str(), "codex");
    assert_eq!(tsub_cell.launch.model.as_deref(), Some("sol"));
    assert_eq!(tsub_cell.launch.effort.as_deref(), Some("high"));
    assert_eq!(
        crate::harness::subagent_policy::allowed_specs(
            tsub_cell.launch.profile.as_deref(),
            Some("codex"),
            ProfileScope::Subagents,
            &effective.profiles,
            &effective.subagent_profiles,
        ),
        None
    );

    // Inline layout holding a harness-base cell and a Markdown cell under `--harness codex` with
    // `--tier` or `--model`: both cells land on codex with the routed model and keep lead's craft.
    for (label, overrides, expected_model, expect_tier) in [
        (
            "claude,lead --harness codex --tier senior",
            LaunchOverrides {
                harness: Some(codex),
                tier: Some(crate::config::tiers::ModelTier::Senior),
                ..Default::default()
            },
            "astra",
            Some(crate::config::tiers::ModelTier::Senior),
        ),
        (
            "claude,lead --harness codex --model gpt-6",
            LaunchOverrides {
                harness: Some(codex),
                preset: crate::agents::LaunchPreset {
                    model: Some("gpt-6".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            "gpt-6",
            None,
        ),
    ] {
        let finalized = resolve::resolve_finalized_layout(
            None,
            &machine,
            &effective,
            ProfileScope::Agents,
            Some("claude,lead"),
            None,
            &overrides,
            None,
            None,
            None,
            false,
            None,
            crate::harness::plan::EmbeddedAdmission::None,
            jiff::Timestamp::now(),
        )
        .expect(label);
        let cells: Vec<_> = finalized.resolved.layout.agent_cells().collect();
        assert_eq!(cells.len(), 2, "{label}");
        for (idx, cell) in cells.iter().enumerate() {
            assert_eq!(cell.kind.as_str(), "codex", "{label} cell {idx}");
            assert_eq!(
                cell.launch.model.as_deref(),
                Some(expected_model),
                "{label} cell {idx}"
            );
            assert_eq!(
                cell.launch
                    .tier
                    .as_ref()
                    .map(|stamp| (stamp.tier, stamp.model.as_str())),
                expect_tier.map(|tier| (tier, expected_model)),
                "{label} cell {idx}"
            );
        }
        assert!(
            cells[1]
                .append_system_prompt_files
                .iter()
                .any(|src| src.origin().ends_with("agents/lead.md")),
            "{label}: expected lead craft in {:?}",
            cells[1].append_system_prompt_files
        );
    }
}

#[test]
fn review_findings_toml_role_ancestor_tiered_model_and_variant() {
    use crate::config::effective::ProfileScope;
    let mini_args: Vec<String> = crate::agents::find_runtime("opencode-mini")
        .unwrap()
        .variant
        .unwrap()
        .args
        .iter()
        .map(|a| (*a).to_owned())
        .collect();
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("agents")).unwrap();
    std::fs::create_dir(home.path().join("teams")).unwrap();
    for (name, body) in [
        (
            "agents/claude.md",
            "---\ndescription: Claude base\neffort: medium\ntools: [Read]\n---\nClaude house.\n",
        ),
        (
            "agents/codex.md",
            "---\ndescription: Codex base\neffort: medium\ntools: [Read]\n---\nCodex house.\n",
        ),
        (
            "agents/opencode.md",
            "---\ndescription: OpenCode base\neffort: medium\ntools: [Read]\n---\nOpenCode house.\n",
        ),
        (
            "agents/psol.md",
            "---\ndescription: Sol ancestor\nharness: codex\nmodel: sol\neffort: low\ntools: [+Bash]\n---\nPsol craft.\n",
        ),
        (
            "agents/tiered_anc.md",
            "---\ndescription: Tiered ancestor\nharness: codex\ntier: senior\ntools: [+Bash]\n---\nTiered anc craft.\n",
        ),
        (
            "agents/oc_base.md",
            "---\ndescription: OpenCode ancestor\nharness: opencode\ntools: [+Bash]\n---\nOc base craft.\n",
        ),
        (
            "agents/reviewer.md",
            "---\ndescription: Reviewer\nextends: psol\nmodel: opus\neffort: high\n---\nReviewer craft.\n",
        ),
        (
            "agents/tiered_child.md",
            "---\ndescription: Tiered child\nextends: psol\ntier: senior\n---\nTiered child craft.\n",
        ),
        (
            "agents/model_child.md",
            "---\ndescription: Model child\nextends: tiered_anc\nmodel: opus\n---\nModel child craft.\n",
        ),
        (
            "agents/oc_reviewer.md",
            "---\ndescription: Oc reviewer\nextends: oc_base\nmodel: opus\n---\nOc reviewer craft.\n",
        ),
        (
            "teams/crew.md",
            "---\ndescription: Crew\nleader: reviewer\nstages: [Review]\nroles:\n  - profile: psol\n    role: reviewer\n    model: opus\n    effort: high\n    owns: [Review]\n---\nTeam.\n",
        ),
    ] {
        std::fs::write(home.path().join(name), body).unwrap();
    }
    std::fs::create_dir_all(repo.path().join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(repo.path().join(".rimz/teams")).unwrap();
    for (rel, body) in [
        (
            "agents/toml_claude.md",
            "---\ndescription: Repo claude\nharness: claude\nmodel: opus\n---\nRepo claude.\n",
        ),
        (
            "agents/toml_codex.md",
            "---\ndescription: Repo codex\nharness: codex\nmodel: sol\n---\nRepo codex.\n",
        ),
        (
            "agents/toml_sub.md",
            "---\ndescription: Repo sub\nextends: toml_codex\n---\nRepo sub.\n",
        ),
        (
            "agents/toml_sub_opus.md",
            "---\ndescription: Repo sub opus\nextends: toml_codex\nmodel: opus\n---\nRepo sub opus.\n",
        ),
        (
            "agents/toml_other.md",
            "---\ndescription: Repo other\nextends: toml_codex\nmodel: astra\n---\nRepo other.\n",
        ),
        (
            "teams/toml_squad.md",
            "---\ndescription: Repo squad\nleader: lead\nstages: [Work]\nroles:\n  - role: lead\n    profile: toml_claude\n    model: sonnet\n    owns: [Work]\n---\nSquad.\n",
        ),
        (
            "teams/toml_squad_native.md",
            "---\ndescription: Repo squad native\nleader: lead\nstages: [Work]\nroles:\n  - role: lead\n    profile: toml_claude\n    model: sol\n    owns: [Work]\n---\nSquad native.\n",
        ),
    ] {
        std::fs::write(repo.path().join(".rimz").join(rel), body).unwrap();
    }
    crate::trust::grant_with_roots(repo.path(), home.path()).unwrap();
    let machine = crate::config::MachineConfig::parse_text(
        &home.path().join("config.toml"),
        "[tiers]\nintern = [\"luna\"]\njunior = [\"opencode/gpt-5.4-mini\", \"haiku\"]\n",
        home.path(),
    )
    .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, repo.path(), home.path()).unwrap();

    // Finding 1: TOML and Markdown roles writing a foreign model refuse under `--harness codex`,
    // while a role writing a codex-native model succeeds.
    let codex = crate::agents::resolve_harness("codex").unwrap();
    let opencode = crate::agents::resolve_harness("opencode").unwrap();
    let opencode_mini = crate::agents::resolve_harness("opencode-mini").unwrap();
    for (spec, expected_model) in [
        ("toml_squad", "sonnet"),
        ("toml_squad.lead", "sonnet"),
        ("crew.reviewer", "opus"),
    ] {
        let err = resolve::resolve_finalized_layout(
            None,
            &machine,
            &effective,
            ProfileScope::Agents,
            Some(spec),
            None,
            &LaunchOverrides {
                harness: Some(codex),
                ..Default::default()
            },
            None,
            None,
            None,
            false,
            None,
            crate::harness::plan::EmbeddedAdmission::None,
            jiff::Timestamp::now(),
        )
        .expect_err(&format!("{spec} --harness codex must refuse"))
        .to_string();
        assert!(
            err.contains("Team role `")
                && err.contains(expected_model)
                && err.contains("`harness` alone does not change the model"),
            "{spec}: {err}"
        );
    }
    let f1_native_alone = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        ProfileScope::Agents,
        Some("toml_squad_native"),
        None,
        &LaunchOverrides {
            harness: Some(codex),
            ..Default::default()
        },
        None,
        None,
        None,
        false,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect_err("toml_squad_native --harness codex alone must refuse")
    .to_string();
    assert!(
        f1_native_alone.contains("Team role `toml_squad_native.")
            && f1_native_alone.contains("`sol`"),
        "{f1_native_alone}"
    );
    let f1_native = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        ProfileScope::Agents,
        Some("toml_squad_native"),
        None,
        &LaunchOverrides {
            harness: Some(codex),
            preset: crate::agents::LaunchPreset {
                model: Some("sol".into()),
                ..Default::default()
            },
            ..Default::default()
        },
        None,
        None,
        None,
        false,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect("toml_squad_native --harness codex --model sol");
    let f1_native_cell = f1_native.resolved.layout.agent_cells().next().unwrap();
    assert_eq!(f1_native_cell.kind.as_str(), "codex");
    assert_eq!(f1_native_cell.launch.model.as_deref(), Some("sol"));
    assert!(f1_native.warnings.is_empty(), "{:?}", f1_native.warnings);

    // Direct, supervised, and replay parity under `--harness` and `--model`.
    for (label, spec, harness, model_flag, expected_kind, expected_model) in [
        (
            "reviewer --harness codex --model sol",
            "reviewer",
            codex,
            Some("sol"),
            "codex",
            "sol",
        ),
        (
            "crew --harness codex --model sol",
            "crew",
            codex,
            Some("sol"),
            "codex",
            "sol",
        ),
        (
            "oc_reviewer --harness opencode --model sonnet",
            "oc_reviewer",
            opencode,
            Some("sonnet"),
            "opencode",
            "sonnet",
        ),
        (
            "toml_claude --harness codex --model sol",
            "toml_claude",
            codex,
            Some("sol"),
            "codex",
            "sol",
        ),
        (
            "toml_squad --harness codex --model sol",
            "toml_squad",
            codex,
            Some("sol"),
            "codex",
            "sol",
        ),
    ] {
        let finalized = resolve::resolve_finalized_layout(
            None,
            &machine,
            &effective,
            ProfileScope::Agents,
            Some(spec),
            None,
            &LaunchOverrides {
                harness: Some(harness),
                preset: crate::agents::LaunchPreset {
                    model: model_flag.map(str::to_owned),
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
            None,
            None,
            false,
            None,
            crate::harness::plan::EmbeddedAdmission::None,
            jiff::Timestamp::now(),
        )
        .unwrap_or_else(|err| panic!("{label}: {err}"));
        let cell = finalized.resolved.layout.agent_cells().next().unwrap();
        assert_eq!(cell.kind.as_str(), expected_kind, "{label}");
        assert_eq!(
            cell.launch.model.as_deref(),
            Some(expected_model),
            "{label}"
        );
        assert_eq!(cell.launch.tier, None, "{label}");
        if !matches!(spec, "crew" | "toml_squad") {
            let workspace =
                crate::workspace::WorkspaceResolver::resolve(repo.path(), None).unwrap();
            let state = crate::StatePaths::for_project_root(&workspace.project_root).unwrap();
            let runtime = crate::RuntimePaths::for_state(&state).unwrap();
            let facts = seat_resolver::ResolveFacts::read(
                &runtime,
                &state,
                &workspace.project_root,
                &machine,
                jiff::Timestamp::now(),
            );
            let mut seat = crate::harness::seat::SeatRequest::for_profile(spec);
            seat.harness = Some(harness);
            seat.model = model_flag.map(str::to_owned);
            let knobs = LaunchKnobs::default();
            let resolved = seat_resolver::resolve_seat(
                &seat,
                seat_resolver::SeatContext::Supervised(seat_resolver::SupervisedSeatContext {
                    prompt: "check",
                    subagent: false,
                    subagent_profile: false,
                    background: false,
                    team_seat_alone: false,
                    call: None,
                    knobs: &knobs,
                    caller: None,
                    lane: None,
                    parent_isolation: None,
                    machine: &machine,
                    effective: &effective,
                    embedded: crate::harness::plan::EmbeddedAdmission::None,
                }),
                &facts,
            )
            .unwrap_or_else(|err| panic!("supervised {label}: {}", err.source));
            assert_eq!(resolved.cell.kind.as_str(), expected_kind, "sup {label}");
            assert_eq!(
                resolved.cell.launch.model.as_deref(),
                Some(expected_model),
                "sup {label}"
            );
        }
        // Replay from what fresh launch recorded must match with no degrade.
        let record = crate::agents::LaunchRecord {
            model: cell.launch.model.clone(),
            effort: cell.launch.effort.clone(),
            harness: Some(harness.name().to_owned()),
            ..Default::default()
        };
        let posture = match spec {
            "crew" => crate::harness::resume::resolve_member_posture(
                crate::harness::resume::PostureRequest {
                    record: Some(&record),
                    profile: cell.launch.profile.as_deref(),
                    kind: &cell.kind,
                    stamped_mode: cell.launch.mode,
                    stamped_tier: cell.launch.tier.as_deref(),
                    stamped_middleware: None,
                    stamped_labels: None,
                },
                &effective.profiles,
                None,
                &effective.teams,
                Some("crew"),
                Some("reviewer"),
                &crate::config::Selection::default(),
            ),
            "toml_squad" => crate::harness::resume::resolve_member_posture(
                crate::harness::resume::PostureRequest {
                    record: Some(&record),
                    profile: cell.launch.profile.as_deref(),
                    kind: &cell.kind,
                    stamped_mode: cell.launch.mode,
                    stamped_tier: cell.launch.tier.as_deref(),
                    stamped_middleware: None,
                    stamped_labels: None,
                },
                &effective.profiles,
                None,
                &effective.teams,
                Some("toml_squad"),
                Some("lead"),
                &crate::config::Selection::default(),
            ),
            _ => crate::harness::resume::resolve_posture(
                crate::harness::resume::PostureRequest {
                    record: Some(&record),
                    profile: cell.launch.profile.as_deref(),
                    kind: &cell.kind,
                    stamped_mode: cell.launch.mode,
                    stamped_tier: cell.launch.tier.as_deref(),
                    stamped_middleware: None,
                    stamped_labels: None,
                },
                &effective.profiles,
                None,
            ),
        };
        assert!(
            posture.degraded.is_none(),
            "replay {label}: {:?}",
            posture.degraded
        );
        assert_eq!(
            posture.launch.model.as_deref(),
            Some(expected_model),
            "replay {label}"
        );
    }

    // Finding 8: `--harness <variant>` with `--tier` on a harness base keeps the variant on the
    // pinned kind, and replays on opencode while D6 discards it on another kind.
    let f8_match = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        ProfileScope::Agents,
        Some("claude"),
        None,
        &LaunchOverrides {
            harness: Some(opencode_mini),
            tier: Some(crate::config::tiers::ModelTier::Junior),
            ..Default::default()
        },
        None,
        None,
        None,
        false,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect("claude --harness opencode-mini --tier junior");
    let f8_cell = f8_match.resolved.layout.agent_cells().next().unwrap();
    assert_eq!(f8_cell.kind.as_str(), "opencode");
    assert!(
        f8_cell.args.starts_with(&mini_args),
        "expected opencode-mini args {mini_args:?} in {:?}",
        f8_cell.args
    );

    // Replay on `opencode` keeps `opencode-mini` variant args; replay on another kind (`claude`)
    // drops them.
    let f8_record_oc = crate::agents::LaunchRecord {
        model: f8_cell.launch.model.clone(),
        effort: f8_cell.launch.effort.clone(),
        agent: Some("opencode-mini".into()),
        ..Default::default()
    };
    let f8_replay_oc = crate::harness::resume::resolve_posture(
        crate::harness::resume::PostureRequest {
            record: Some(&f8_record_oc),
            profile: Some("claude"),
            kind: &crate::ids::AgentKind::new_unchecked("opencode"),
            stamped_mode: f8_cell.launch.mode,
            stamped_tier: f8_cell.launch.tier.as_deref(),
            stamped_middleware: None,
            stamped_labels: None,
        },
        &effective.profiles,
        None,
    );
    assert!(
        f8_replay_oc.degraded.is_none(),
        "{:?}",
        f8_replay_oc.degraded
    );
    assert!(
        f8_replay_oc.launch.args.starts_with(&mini_args),
        "opencode replay must keep opencode-mini args: {:?}",
        f8_replay_oc.launch.args
    );
    let f8_replay_claude = crate::harness::resume::resolve_posture(
        crate::harness::resume::PostureRequest {
            record: Some(&f8_record_oc),
            profile: Some("claude"),
            kind: &crate::ids::AgentKind::new_unchecked("claude"),
            stamped_mode: f8_cell.launch.mode,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &effective.profiles,
        None,
    );
    assert!(
        f8_replay_claude.degraded.is_none(),
        "{:?}",
        f8_replay_claude.degraded
    );
    assert!(
        !f8_replay_claude.launch.args.starts_with(&mini_args),
        "claude replay must drop opencode-mini args: {:?}",
        f8_replay_claude.launch.args
    );
}

#[test]
fn launch_and_replay_engine_matrix_matches_one_chain_rule() {
    use crate::config::effective::ProfileScope;
    let mini_args: Vec<String> = crate::agents::find_runtime("opencode-mini")
        .unwrap()
        .variant
        .unwrap()
        .args
        .iter()
        .map(|a| (*a).to_owned())
        .collect();
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("agents")).unwrap();
    std::fs::create_dir(home.path().join("teams")).unwrap();
    // Intentionally omit `agents/antigravity.md`: a bare `antigravity` stays native, and a
    // definition onto it runs on the built-in base.
    for (name, body) in [
        (
            "agents/claude.md",
            "---\ndescription: Claude base\neffort: medium\ntools: [Read]\n---\nClaude house.\n",
        ),
        (
            "agents/codex.md",
            "---\ndescription: Codex base\neffort: medium\ntools: [Read]\n---\nCodex house.\n",
        ),
        (
            "agents/opencode.md",
            "---\ndescription: OpenCode base\neffort: medium\ntools: [Read]\n---\nOpenCode house.\n",
        ),
        (
            "agents/md_anc.md",
            "---\ndescription: Markdown ancestor\nharness: codex\nmodel: sol\neffort: low\n---\nAnc craft.\n",
        ),
        (
            "agents/md_l.md",
            "---\ndescription: Markdown leaf\nextends: md_anc\nmodel: opus\neffort: high\n---\nLeaf craft.\n",
        ),
        (
            "agents/x_model.md",
            "---\ndescription: X model\nharness: codex\nmodel: sol\n---\nX model craft.\n",
        ),
        (
            "agents/x_tier.md",
            "---\ndescription: X tier\nharness: codex\ntier: senior\n---\nX tier craft.\n",
        ),
        (
            "agents/x_plain.md",
            "---\ndescription: X plain\nharness: codex\n---\nX plain craft.\n",
        ),
        (
            "teams/md_team.md",
            "---\ndescription: Markdown team\nleader: lead\nstages: [Plan]\nroles:\n  - profile: md_anc\n    role: lead\n    model: sonnet\n    owns: [Plan]\n---\nMd team.\n",
        ),
    ] {
        std::fs::write(home.path().join(name), body).unwrap();
    }
    std::fs::create_dir_all(repo.path().join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(repo.path().join(".rimz/teams")).unwrap();
    for (rel, body) in [
        (
            "agents/toml_anc.md",
            "---\ndescription: Repo ancestor\nharness: codex\nmodel: sol\n---\nRepo anc.\n",
        ),
        (
            "agents/toml_l.md",
            "---\ndescription: Repo leaf\nextends: toml_anc\nmodel: opus\n---\nRepo leaf.\n",
        ),
        (
            "agents/x_toml.md",
            "---\ndescription: Repo X\nharness: codex\nmodel: astra\n---\nRepo X.\n",
        ),
        (
            "teams/toml_team.md",
            "---\ndescription: Repo team\nleader: lead\nstages: [Work]\nroles:\n  - role: lead\n    profile: toml_l\n    model: sonnet\n    owns: [Work]\n---\nRepo team.\n",
        ),
    ] {
        std::fs::write(repo.path().join(".rimz").join(rel), body).unwrap();
    }
    crate::trust::grant_with_roots(repo.path(), home.path()).unwrap();
    let machine = crate::config::MachineConfig::parse_text(
        &home.path().join("config.toml"),
        "[tiers]\nsenior = [\"opus\", \"astra\"]\n",
        home.path(),
    )
    .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, repo.path(), home.path()).unwrap();

    // The engine rule itself is pinned in `config::engine::tests`. These rows prove that every
    // launched form (Markdown, TOML, harness base, bare kind, TOML seat, Markdown seat) and every
    // override/flag path (`--harness` kind/variant, `--model`, `--tier`) reaches the engine on
    // fresh launch and round-trips through `LaunchRecord` on replay.
    use crate::config::tiers::ModelTier::Senior;
    let cases = [
        // (spec, team_role, harness, model, tier) -> (kind, mini_variant, model, tier)
        // Every launched form with no flags.
        (
            ("md_l", None, None, None, None),
            ("claude", false, Some("opus"), None),
        ),
        (
            ("toml_l", None, None, None, None),
            ("claude", false, Some("opus"), None),
        ),
        (
            ("claude", None, None, None, None),
            ("claude", false, None, None),
        ),
        (
            ("antigravity", None, None, None, None),
            ("antigravity", false, None, None),
        ),
        (
            (
                "toml_team.lead",
                Some(("toml_team", "lead")),
                None,
                None,
                None,
            ),
            ("claude", false, Some("sonnet"), None),
        ),
        (
            ("md_team.lead", Some(("md_team", "lead")), None, None, None),
            ("claude", false, Some("sonnet"), None),
        ),
        // `--harness` forms: compatible kind + model, variant, bare kind + model/tier.
        (
            ("md_l", None, Some("pi"), Some("opus"), None),
            ("pi", false, Some("opus"), None),
        ),
        (
            ("toml_l", None, Some("opencode"), Some("opus"), None),
            ("opencode", false, Some("opus"), None),
        ),
        (
            ("claude", None, Some("codex"), Some("astra"), None),
            ("codex", false, Some("astra"), None),
        ),
        (
            ("toml_l", None, Some("antigravity"), Some("neon"), None),
            ("antigravity", false, Some("neon"), None),
        ),
        // `--model` and `--tier` flags, including bare kind and variant pin.
        (
            ("md_l", None, None, Some("haiku"), None),
            ("claude", false, Some("haiku"), None),
        ),
        (
            (
                "toml_team.lead",
                Some(("toml_team", "lead")),
                Some("codex"),
                Some("gpt-6"),
                None,
            ),
            ("codex", false, Some("gpt-6"), None),
        ),
        (
            ("antigravity", None, None, None, Some(Senior)),
            ("claude", false, Some("opus"), Some(Senior)),
        ),
        (
            ("md_l", None, Some("codex"), None, Some(Senior)),
            ("codex", false, Some("astra"), Some(Senior)),
        ),
        (
            (
                "md_team.lead",
                Some(("md_team", "lead")),
                Some("opencode-mini"),
                None,
                Some(Senior),
            ),
            ("opencode", true, Some("opus"), Some(Senior)),
        ),
    ];

    for ((spec, team_role, harness_name, model, tier), (exp_kind, exp_mini, exp_model, exp_tier)) in
        cases
    {
        let harness = harness_name.map(|name| crate::agents::resolve_harness(name).unwrap());
        let label = format!("L={spec} H={harness_name:?} model={model:?} tier={tier:?}");
        let finalized = resolve::resolve_finalized_layout(
            None,
            &machine,
            &effective,
            ProfileScope::Agents,
            Some(spec),
            None,
            &LaunchOverrides {
                harness,
                tier,
                preset: crate::agents::LaunchPreset {
                    model: model.map(str::to_owned),
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
            None,
            None,
            false,
            None,
            crate::harness::plan::EmbeddedAdmission::None,
            jiff::Timestamp::now(),
        )
        .unwrap_or_else(|err| panic!("fresh {label}: {err}"));
        let cell = finalized.resolved.layout.agent_cells().next().unwrap();
        assert_eq!(cell.kind.as_str(), exp_kind, "fresh kind {label}");
        assert_eq!(
            cell.args.starts_with(&mini_args),
            exp_mini,
            "fresh variant {label}: {:?}",
            cell.args
        );
        assert_eq!(
            cell.launch.model.as_deref(),
            exp_model,
            "fresh model {label}"
        );
        assert_eq!(
            cell.launch.tier.as_ref().map(|t| t.tier),
            exp_tier,
            "fresh tier {label}"
        );

        // Replay from what fresh launch recorded: must end on identical
        // (kind, variant, model, tier) with no degrade.
        let record = crate::agents::LaunchRecord {
            model: cell.launch.model.clone(),
            effort: cell.launch.effort.clone(),
            harness: harness.map(|rt| rt.name().to_owned()),
            ..Default::default()
        };
        let request = crate::harness::resume::PostureRequest {
            record: Some(&record),
            profile: cell.launch.profile.as_deref(),
            kind: &cell.kind,
            stamped_mode: cell.launch.mode,
            stamped_tier: cell.launch.tier.as_deref(),
            stamped_middleware: None,
            stamped_labels: None,
        };
        let posture = if let Some((team_name, role_name)) = team_role {
            crate::harness::resume::resolve_member_posture(
                request,
                &effective.profiles,
                None,
                &effective.teams,
                Some(team_name),
                Some(role_name),
                &crate::config::Selection::default(),
            )
        } else {
            crate::harness::resume::resolve_posture(request, &effective.profiles, None)
        };
        assert!(
            posture.degraded.is_none(),
            "replay {label}: degraded {:?}",
            posture.degraded
        );
        assert_eq!(
            posture.launch.args.starts_with(&mini_args),
            exp_mini,
            "replay variant {label}: {:?}",
            posture.launch.args
        );
        assert_eq!(
            posture.launch.model.as_deref(),
            exp_model,
            "replay model {label}"
        );
        assert_eq!(
            posture.launch.tier.as_ref().map(|t| t.tier),
            exp_tier,
            "replay tier {label}"
        );
    }
}

#[test]
fn a_worktree_launch_preflights_skills_in_the_checkout_it_runs_in() {
    if std::env::var_os("RIMZ_TEST_WORKTREE_PREFLIGHT_SKILL").is_none() {
        let home = tempfile::tempdir().unwrap();
        let rimz_dir = home.path().join(".rimz");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "launcher::tests::a_worktree_launch_preflights_skills_in_the_checkout_it_runs_in",
                "--nocapture",
            ])
            .env("HOME", home.path())
            .env("CLAUDE_CONFIG_DIR", home.path().join(".claude"))
            .env("RIMZ_HOME", &rimz_dir)
            .env("RIMZ_AGENTS_HOME", &rimz_dir)
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_dir)
            .env("RIMZ_TEST_WORKTREE_PREFLIGHT_SKILL", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    struct AcceptAll;
    impl Interaction for AcceptAll {
        fn cross_repo(&mut self, _: &crate::ResolvedWorkspace) -> anyhow::Result<bool> {
            Ok(true)
        }
        fn unmanaged_checkout(&mut self, _: &str, _: &std::path::Path) -> anyhow::Result<bool> {
            Ok(true)
        }
        fn notice(&mut self, _: Notice<'_>) -> anyhow::Result<()> {
            Ok(())
        }
    }

    crate::agents::find_definition("claude")
        .unwrap()
        .install_hooks(
            &crate::agents::ambient_env(),
            crate::agents::HookInstallOptions::default(),
        )
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    init_repo(&repo);
    let workspace = crate::workspace::WorkspaceResolver::resolve(&repo, None).unwrap();
    let state = crate::StatePaths::for_project_root(&repo).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let config = crate::config::WorktreeConfig::default();
    let feat = crate::worktree::worktree_path(&repo, &config, "feat").unwrap();
    let output = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["worktree", "add", "-b", "feat"])
        .arg(&feat)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let skill = feat.join(".claude/skills/feat-skill");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: feat-skill\ndescription: Feat.\n---\nFeat.\n",
    )
    .unwrap();
    let mut cell = agent_cell("claude");
    cell.skills = Some(vec!["feat-skill".parse().unwrap()]);
    let default_login =
        crate::agents::ProviderLogin::default_for(AgentKind::new_unchecked("claude"));
    let accounts = crate::config::AccountsConfig::default();
    let check = |workspace: &crate::ResolvedWorkspace, checkout| {
        check_cell(
            workspace,
            &runtime,
            &cell,
            &default_login,
            &accounts,
            crate::config::Isolation::Host,
            CellStart::Launch(None),
            &mut HashSet::new(),
            &mut HashSet::new(),
            |_| "rimz hooks trust claude".to_owned(),
            None,
            None,
            None,
            checkout,
            &mut AcceptAll,
        )
        .map(drop)
    };
    let existing = existing_launch_worktree(&workspace, &config, Some("feat"))
        .unwrap()
        .expect("the feat worktree exists");
    assert_eq!(existing.worktree_root, feat);
    assert_eq!(
        existing
            .cwd_project_root
            .as_ref()
            .map(|root| root.canonicalize().unwrap()),
        Some(repo.canonicalize().unwrap()),
        "the tree's folder-trust hint is its repository's primary checkout"
    );
    check(&existing, crate::harness::launch::PreflightCheckout::Cwd)
        .unwrap_or_else(|err| panic!("the feat worktree holds the listed skill: {err:#}"));
    for name in [Some("fresh"), None] {
        assert!(
            existing_launch_worktree(&workspace, &config, name)
                .unwrap()
                .is_none(),
            "{name:?}: the launch creates its checkout"
        );
    }
    check(
        &workspace,
        crate::harness::launch::PreflightCheckout::Pending,
    )
    .unwrap_or_else(|err| panic!("a checkout yet to exist never reads the caller's: {err:#}"));
    let err = check(&workspace, crate::harness::launch::PreflightCheckout::Cwd)
        .expect_err("the caller's checkout lacks the listed skill");
    assert!(
        err.to_string().contains("unknown skill 'feat-skill'"),
        "{err:#}"
    );
}

#[test]
fn a_team_leader_births_the_room_only_when_it_has_no_live_session() {
    let unavailable = || {
        anyhow::Error::from(crate::room::LiveRoomErr::Unavailable {
            session_name: "rimz-demo".into(),
        })
    };
    assert_eq!(leader_entry(Ok(7)).unwrap(), Some(7));
    assert_eq!(leader_entry::<u8>(Err(unavailable())).unwrap(), None);
    let probe = anyhow::Error::from(crate::room::LiveRoomErr::from(
        crate::mux::MuxErr::NoMuxFound,
    ));
    for error in [probe, anyhow::anyhow!("reading the room record")] {
        let wording = error.to_string();
        assert_eq!(
            leader_entry::<u8>(Err(error)).unwrap_err().to_string(),
            wording
        );
    }
}

#[test]
fn supervised_parent_hydration_reads_sidecar_and_handles_vanished_row() {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::StatePaths::for_project_root(dir.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let store = crate::Store::open(state.clone(), runtime.clone()).unwrap();

    // Seed a parent lifecycle event with opus, then write an idle `/model` switch in the sidecar.
    let workspace_id = crate::ids::WorkspaceId::from_project_root(dir.path());
    let mut obs = crate::agents::AgentLifecycleObservation::new(
        Some(AgentSessionId::from("parent-1")),
        crate::agents::LifecycleSignal::Registered,
    );
    obs.launch.model = Some("claude-opus-4-8".to_owned());
    let envelope = crate::store::event::EventEnvelope::agent_lifecycle(
        workspace_id,
        "session",
        "claude",
        "SessionStart",
        &obs,
    );
    crate::store::event_log::append(&store.paths().events_log, &envelope).unwrap();

    let mut context = crate::agents::AgentContext::new("claude", jiff::Timestamp::now());
    context.model_id = Some("claude-sonnet-4-6".to_owned());
    crate::store::agent_context::write(
        store.runtime_paths(),
        "claude",
        "parent-1",
        &context,
        None,
        false,
    )
    .unwrap();

    let projection = store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap();
    let raw_caller = projection
        .agents
        .iter()
        .find(|row| row.agent_id.as_str() == "parent-1")
        .expect("raw caller row");
    assert!(
        raw_caller.context.is_none(),
        "Audit projection carries no sidecar"
    );

    let hydrated = supervised::hydrate_subagent_parent(&store, raw_caller).unwrap();
    assert_eq!(hydrated.current_model(), Some("claude-sonnet-4-6"));

    // Vanished parent row: keeps caller row as is (including its known model, kind, and login).
    let mut vanished = AgentState::stub("claude", "vanished-1", AgentStatus::Running);
    vanished.model = Some("claude-opus-4-8".to_owned());
    vanished.login = Some("work".parse().unwrap());
    let fallback = supervised::hydrate_subagent_parent(&store, &vanished).unwrap();
    assert_eq!(fallback.kind.as_str(), "claude");
    assert_eq!(fallback.login, vanished.login);
    assert_eq!(fallback.current_model(), Some("claude-opus-4-8"));

    // Store read error must propagate rather than silently degrading.
    std::fs::remove_file(&store.paths().events_log).unwrap();
    std::fs::create_dir(&store.paths().events_log).unwrap();
    assert!(
        supervised::hydrate_subagent_parent(&store, raw_caller).is_err(),
        "store-read failure must propagate"
    );
}

#[test]
fn apply_picker_harness_refuses_cross_kind_and_switches_same_kind_variant() {
    let mut layout = crate::harness::spec::LayoutSpec::single(crate::harness::spec::Cell::agent(
        AgentKind::new_unchecked("opencode"),
    ));
    layout.agent_cells_mut().next().unwrap().args = vec!["--standalone".into()];
    let pi = crate::agents::resolve_harness("pi").unwrap();
    let err = apply_picker_harness(&mut layout, pi)
        .unwrap_err()
        .to_string();
    assert!(err.contains("opencode") && err.contains("pi"), "{err}");

    let mini = crate::agents::resolve_harness("opencode-mini").unwrap();
    apply_picker_harness(&mut layout, mini).expect("same-kind variant picker switch");
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.args, vec!["mini", "--standalone"]);
    assert_eq!(
        cell.launch
            .record
            .as_deref()
            .and_then(|record| record.harness.as_deref()),
        Some("opencode-mini")
    );

    let full = crate::agents::resolve_harness("opencode").unwrap();
    apply_picker_harness(&mut layout, full).expect("same-kind full picker switch");
    let cell = layout.agent_cells().next().unwrap();
    assert_eq!(cell.args, vec!["--standalone"]);
    assert_eq!(
        cell.launch
            .record
            .as_deref()
            .and_then(|record| record.harness.as_deref()),
        Some("opencode")
    );
}

#[test]
fn unattended_refusals_raise_typed_error_with_exact_messages() {
    assert_eq!(UnattendedRefusal::EXIT_CODE, 3);

    let room_root = PathBuf::from("/repos/room");
    let git_root = PathBuf::from("/repos/current");
    let workspace = crate::ResolvedWorkspace {
        workspace_id: crate::WorkspaceId::from_project_root(&room_root),
        session_name: "rimz-room".to_owned(),
        project_root: room_root.clone(),
        cwd_project_root: Some(git_root.clone()),
        root_class: crate::workspace::RootClass::Repo,
        worktree_root: room_root.clone(),
        worktree_branch: Some("main".to_owned()),
        mux_hint: None,
    };
    let cross_repo = Unattended
        .cross_repo(&workspace)
        .expect_err("different roots must refuse");
    assert_eq!(
        cross_repo.to_string(),
        "room root /repos/room differs from current Git root /repos/current; pass --root /repos/current (or run from the room's checkout) for a non-interactive launch"
    );
    assert!(matches!(
        cross_repo.downcast_ref::<UnattendedRefusal>(),
        Some(UnattendedRefusal::CrossRepo {
            room_root: r,
            git_root: g,
        }) if r == &room_root && g == &git_root
    ));

    let unmanaged = Unattended
        .unmanaged_checkout("review", Path::new("/repos/review"))
        .expect_err("unmanaged checkout must refuse");
    assert_eq!(
        unmanaged.to_string(),
        "worktree `review` is not RimZ-managed; rerun in a terminal to confirm entering it"
    );
    assert!(matches!(
        unmanaged.downcast_ref::<UnattendedRefusal>(),
        Some(UnattendedRefusal::UnmanagedCheckout { name }) if name == "review"
    ));

    let env = std::collections::BTreeMap::from([("HOME".to_owned(), "/home/tester".to_owned())]);
    crate::utils::env::with_frame(env, PathBuf::from("/home/tester"), || {
        let home_refusal = UnattendedRefusal::CrossRepo {
            room_root: PathBuf::from("/home/tester/room/sub/.."),
            git_root: PathBuf::from("/home/tester/room/../other"),
        };
        assert_eq!(
            home_refusal.to_string(),
            "room root ~/room differs from current Git root ~/other; pass --root /home/tester/other (or run from the room's checkout) for a non-interactive launch"
        );
    });
}

#[test]
fn lane_bare_role_resolves_against_home_cohort_when_repo_shadows_team() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::create_dir_all(home.path().join("teams")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/teams")).unwrap();
    std::fs::write(
        home.path().join("agents/worker.md"),
        "---\ndescription: Home worker\nharness: claude\n---\nHome worker.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("teams/crew.md"),
        "---\ndescription: Home crew\nleader: lead\nstages: [HomeStage]\nroles:\n  - role: lead\n    profile: worker\n    owns: [HomeStage]\n  - role: planner\n    profile: worker\n    mode: ask\n---\nHome crew.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/worker.md"),
        "---\ndescription: Repo worker\nharness: claude\n---\nRepo worker.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/teams/crew.md"),
        "---\ndescription: Repo crew\nleader: lead\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: worker\n    owns: [RepoStage]\n  - role: scout\n    profile: worker\n    mode: yolo\n---\nRepo crew.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();

    let lane: crate::ids::LaneName = "crew-home".parse().unwrap();
    let mut lead =
        crate::agents::AgentState::stub("claude", "home-lead", crate::agents::AgentStatus::Idle);
    lead.team = Some("crew".to_owned());
    lead.role = Some("lead".to_owned());
    lead.profile = Some("crew.lead".to_owned());
    lead.lane = Some(
        crate::ids::Lane::own(
            crate::ids::LaneHome::Worktree,
            project.path().display().to_string(),
        )
        .named(lane.clone()),
    );
    let snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        crate::ids::WorkspaceId::from_project_root(project.path()),
        vec![lead],
        jiff::Timestamp::now(),
    );

    let finalized = resolve::resolve_finalized_layout(
        Some(&snapshot),
        &machine,
        &effective,
        crate::config::effective::ProfileScope::Agents,
        Some("planner"),
        None,
        &LaunchOverrides::default(),
        None,
        None,
        Some(&lane),
        false,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect("bare role of home cohort must resolve against home team");
    let cell = finalized
        .resolved
        .layout
        .agent_cells()
        .next()
        .expect("planner cell");
    assert_eq!(cell.launch.profile.as_deref(), Some("crew.planner"));
    assert_eq!(finalized.resolved.team_name.as_deref(), Some("crew"));
    assert_eq!(cell.launch.role.as_deref(), Some("planner"));
    assert_eq!(cell.launch.mode, Some(crate::agents::PermissionMode::Ask));

    let workspace =
        crate::workspace::WorkspaceResolver::resolve_under(project.path(), None, home.path())
            .unwrap();
    let state = crate::StatePaths::for_project_root(&workspace.project_root).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let facts = seat_resolver::ResolveFacts::read(
        &runtime,
        &state,
        &workspace.project_root,
        &machine,
        jiff::Timestamp::now(),
    );
    let seat = crate::harness::seat::SeatRequest::for_profile("planner");
    let knobs = LaunchKnobs::default();
    let lane_ctx = super::resolve::lane_team_context(Some(&snapshot), Some(&lane));
    let planned = seat_resolver::resolve_seat(
        &seat,
        seat_resolver::SeatContext::Supervised(seat_resolver::SupervisedSeatContext {
            prompt: "check home cohort role",
            subagent: false,
            subagent_profile: false,
            background: false,
            team_seat_alone: false,
            call: None,
            knobs: &knobs,
            caller: None,
            lane: lane_ctx,
            parent_isolation: None,
            machine: &machine,
            effective: &effective,
            embedded: crate::harness::plan::EmbeddedAdmission::None,
        }),
        &facts,
    )
    .expect("supervised bare role in home cohort lane must resolve against home team");
    let sup_cell = &planned.cell;
    assert_eq!(sup_cell.launch.profile.as_deref(), Some("crew.planner"));
    assert_eq!(planned.team_name.as_deref(), Some("crew"));
    assert_eq!(sup_cell.launch.role.as_deref(), Some("planner"));
    assert_eq!(
        sup_cell.launch.mode,
        Some(crate::agents::PermissionMode::Ask)
    );
}

#[test]
fn machine_referrer_prompt_matching_repo_team_does_not_trip_spec_typo_check() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::create_dir_all(home.path().join("workflows/ship")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/teams")).unwrap();
    std::fs::write(
        home.path().join("agents/claude_dev.md"),
        "---\ndescription: Claude dev\nharness: claude\n---\nClaude dev.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("workflows/ship/workflow.js"),
        "export default async function () {}\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/teams/deploy.md"),
        "---\ndescription: Repo deploy team\nleader: lead\nstages: [Ship]\nroles:\n  - role: lead\n    profile: claude_dev\n    owns: [Ship]\n  - role: helper\n    profile: claude_dev\n---\nRepo deploy.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

    let machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();
    assert!(effective.teams.0.contains_key("deploy"));
    assert!(!effective.machine_teams.0.contains_key("deploy"));

    for admission in [
        crate::harness::plan::EmbeddedAdmission::Machine,
        crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
    ] {
        resolve::resolve_finalized_layout(
            None,
            &machine,
            &effective,
            crate::config::effective::ProfileScope::Agents,
            Some("claude"),
            Some("deploy"),
            &LaunchOverrides::default(),
            None,
            None,
            None,
            false,
            None,
            admission,
            jiff::Timestamp::now(),
        )
        .expect("machine referrer prompt matching repo-only team must not trip spec typo check");
    }

    let doorway_err = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        crate::config::effective::ProfileScope::Agents,
        Some("claude"),
        Some("deploy"),
        &LaunchOverrides::default(),
        None,
        None,
        None,
        false,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect_err("doorway prompt matching repo team should still trip spec typo check")
    .to_string();
    assert!(
        doorway_err.contains("looks like another spec cell"),
        "{doorway_err}"
    );

    let workspace =
        crate::workspace::WorkspaceResolver::resolve_under(project.path(), None, home.path())
            .unwrap();
    let state = crate::StatePaths::for_project_root(&workspace.project_root).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    let facts = seat_resolver::ResolveFacts::read(
        &runtime,
        &state,
        &workspace.project_root,
        &machine,
        jiff::Timestamp::now(),
    );
    let seat = crate::harness::seat::SeatRequest::for_profile("claude");
    let knobs = LaunchKnobs::default();
    for admission in [
        crate::harness::plan::EmbeddedAdmission::Machine,
        crate::harness::plan::EmbeddedAdmission::Workflow("ship"),
    ] {
        seat_resolver::resolve_seat(
            &seat,
            seat_resolver::SeatContext::Supervised(seat_resolver::SupervisedSeatContext {
                prompt: "deploy",
                subagent: false,
                subagent_profile: false,
                background: false,
                team_seat_alone: false,
                call: None,
                knobs: &knobs,
                caller: None,
                lane: None,
                parent_isolation: None,
                machine: &machine,
                effective: &effective,
                embedded: admission,
            }),
            &facts,
        )
        .expect("supervised machine referrer prompt matching repo-only team must succeed");
    }

    let sup_doorway_err = seat_resolver::resolve_seat(
        &seat,
        seat_resolver::SeatContext::Supervised(seat_resolver::SupervisedSeatContext {
            prompt: "deploy",
            subagent: false,
            subagent_profile: false,
            background: false,
            team_seat_alone: false,
            call: None,
            knobs: &knobs,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
            effective: &effective,
            embedded: crate::harness::plan::EmbeddedAdmission::None,
        }),
        &facts,
    )
    .expect_err("supervised doorway prompt matching repo team should still trip spec typo check")
    .source
    .to_string();
    assert!(
        sup_doorway_err.contains("looks like another spec cell"),
        "{sup_doorway_err}"
    );
}

#[test]
fn resolve_finalized_layout_effort_clamp_warns_once_and_preserves_explicit_effort() {
    use crate::agents::definition::SkippedPresetField;
    use crate::harness::plan::LaunchFinalizeWarning;

    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::write(
        home.path().join("agents/agy_xhigh.md"),
        "---\ndescription: Agy xhigh\nharness: antigravity\nmodel: neon\neffort: xhigh\ntools: [Read]\n---\nAgy xhigh.\n",
    )
    .unwrap();
    let config_toml = "[models.antigravity]\nmy-carbon = { id = \"gemini-4-carbon\" }\n";
    let machine = crate::config::MachineConfig::parse_text(
        &home.path().join("config.toml"),
        config_toml,
        home.path(),
    )
    .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();

    let run = |model: &str, effort: Option<&str>| {
        let overrides = LaunchOverrides {
            preset: crate::agents::LaunchPreset {
                model: Some(model.to_owned()),
                effort: effort.map(str::to_owned),
                ..Default::default()
            },
            ..Default::default()
        };
        resolve::resolve_finalized_layout(
            None,
            &machine,
            &effective,
            crate::config::effective::ProfileScope::Agents,
            Some("agy_xhigh"),
            None,
            &overrides,
            None,
            None,
            None,
            false,
            None,
            crate::harness::plan::EmbeddedAdmission::None,
            jiff::Timestamp::now(),
        )
        .unwrap()
    };

    for model in ["carbon", "my-carbon"] {
        let clamped = run(model, None);
        let cell = clamped.resolved.layout.agent_cells().next().unwrap();
        assert_eq!(cell.launch.effort.as_deref(), Some("high"), "model={model}");
        assert!(
            cell.args.windows(2).any(|w| w == ["--effort", "high"]),
            "model={model}, args={:?}",
            cell.args
        );
        assert_eq!(
            clamped.warnings,
            vec![LaunchFinalizeWarning::SkippedField {
                profile: "agy_xhigh".to_owned(),
                agent: "antigravity",
                field: SkippedPresetField::EffortLowered {
                    value: "xhigh".to_owned(),
                    level: "high",
                },
            }],
            "model={model}"
        );

        let explicit = run(model, Some("xhigh"));
        let cell = explicit.resolved.layout.agent_cells().next().unwrap();
        assert_eq!(
            cell.launch.effort.as_deref(),
            Some("xhigh"),
            "explicit model={model}"
        );
        assert!(
            cell.args.windows(2).any(|w| w == ["--effort", "xhigh"]),
            "explicit model={model}, args={:?}",
            cell.args
        );
        assert!(
            explicit.warnings.is_empty(),
            "explicit model={model}, warnings={:?}",
            explicit.warnings
        );
    }
}

#[test]
fn added_model_entry_infers_harness_in_definitions_and_flag_overrides() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let pack_src = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(pack_src.path().join("agents")).unwrap();
    std::fs::write(
        pack_src.path().join("rimz-packs.toml"),
        "[[pack]]\nname = \"mypack\"\ndescription = \"Test pack\"\npath = \".\"\n",
    )
    .unwrap();
    std::fs::write(
        pack_src.path().join("agents/pack_xenon.md"),
        "---\ndescription: Pack xenon\nmodel: xenon\ntools: [Read]\n---\nPack xenon.\n",
    )
    .unwrap();
    crate::packs::install(home.path(), pack_src.path()).unwrap();
    std::fs::write(
        home.path().join("agents/home_xenon.md"),
        "---\ndescription: Home xenon\nmodel: xenon\ntools: [Read]\n---\nHome xenon.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/proj_xenon.md"),
        "---\ndescription: Project xenon\nmodel: xenon\ntools: [Read]\n---\nProject xenon.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("agents/claude_worker.md"),
        "---\ndescription: Claude worker\nharness: claude\nmodel: opus\ntools: [Read]\n---\nClaude worker.\n",
    )
    .unwrap();

    let config_toml = "[models.antigravity]\nxenon = { id = \"gemini-xenon\", effort = \"medium\", max-effort = \"high\" }\n";
    let machine = crate::config::MachineConfig::parse_text(
        &home.path().join("config.toml"),
        config_toml,
        home.path(),
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, project.path(), home.path()).unwrap();

    for profile in ["home_xenon", "proj_xenon", "pack_xenon"] {
        let finalized = resolve::resolve_finalized_layout(
            None,
            &machine,
            &effective,
            crate::config::effective::ProfileScope::Agents,
            Some(profile),
            None,
            &LaunchOverrides::default(),
            None,
            None,
            None,
            false,
            None,
            crate::harness::plan::EmbeddedAdmission::None,
            jiff::Timestamp::now(),
        )
        .unwrap_or_else(|err| panic!("{profile}: {err}"));
        let cell = finalized.resolved.layout.agent_cells().next().unwrap();
        assert_eq!(cell.kind.as_str(), "antigravity", "{profile}");
        assert_eq!(cell.launch.model.as_deref(), Some("xenon"), "{profile}");
        assert_eq!(cell.launch.effort.as_deref(), Some("medium"), "{profile}");
    }

    let switched = resolve::resolve_finalized_layout(
        None,
        &machine,
        &effective,
        crate::config::effective::ProfileScope::Agents,
        Some("claude_worker"),
        None,
        &LaunchOverrides {
            preset: crate::agents::LaunchPreset {
                model: Some("xenon".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        },
        None,
        None,
        None,
        false,
        None,
        crate::harness::plan::EmbeddedAdmission::None,
        jiff::Timestamp::now(),
    )
    .expect("--model xenon on claude profile switches to antigravity");
    let cell = switched.resolved.layout.agent_cells().next().unwrap();
    assert_eq!(cell.kind.as_str(), "antigravity");
    assert_eq!(cell.launch.model.as_deref(), Some("xenon"));
    assert_eq!(cell.launch.effort.as_deref(), Some("medium"));

    let claude = crate::agents::find_runtime("claude").unwrap();
    let antigravity = crate::agents::find_runtime("antigravity").unwrap();
    assert!(!claude.runs_model("xenon", machine.models()));
    assert!(antigravity.runs_model("xenon", machine.models()));
    assert!(
        crate::config::engine::HarnessRefusal::check_model(claude, "xenon", machine.models())
            .is_err()
    );
    assert!(
        crate::config::engine::HarnessRefusal::check_model(antigravity, "xenon", machine.models())
            .is_ok()
    );
}

#[test]
fn validate_picker_advises_exact_resume_for_antigravity() {
    let layout = crate::harness::spec::LayoutSpec::single(crate::harness::spec::Cell::agent(
        AgentKind::new_unchecked("antigravity"),
    ));
    let error = validate_picker(&layout, None).unwrap_err().to_string();
    assert_eq!(
        error,
        "antigravity has no session picker; use --resume=<id> for an exact session, or --continue for a cohort"
    );
}
