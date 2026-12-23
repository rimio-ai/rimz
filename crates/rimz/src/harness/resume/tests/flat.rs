//! Flat rebirth resume planning: what `plan_resume` seeds into a reborn
//! session, and what it deliberately leaves out.

use super::*;

#[test]
fn lane_resume_keeps_a_child_forks_profile_table_and_carries_its_scope() {
    let root = tempfile::tempdir().unwrap();
    let mut machine = crate::config::MachineConfig::default();
    machine.agents.profiles = serde_json::from_value(serde_json::json!({
        "worker": {"agent": "claude", "model": "sonnet"}
    }))
    .unwrap();
    machine.subagents.profiles = serde_json::from_value(serde_json::json!({
        "worker": {"agent": "claude", "model": "opus"}
    }))
    .unwrap();
    let mut fork = agent("claude", "fork", "/lane", 0);
    fork.profile = Some("worker".into());
    fork.launch_depth = Some(1);
    fork.profile_scope = Some(ProfileScope::Subagents);
    let mut legacy = agent("claude", "legacy", "/lane", 1);
    legacy.profile = Some("worker".into());
    let agents = [fork, legacy];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .restore(|| Ok(LaneRestoreConfig::load(&machine, root.path(), |_, _, _| None).unwrap()))
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected restore")
    };
    assert_eq!(plan.recovery.entries.len(), 2);
    let actual: Vec<_> = plan
        .recovery
        .entries
        .iter()
        .map(|entry| {
            let RecoveryEntry::Flat(tab) = entry else {
                panic!("expected flat tab")
            };
            assert_eq!(tab.tab.layout.columns[0].panes.len(), 1);
            let request = decode_exec_request(&tab.tab.layout.columns[0].panes[0].argv);
            assert!(!request.subagent);
            (
                request.identity.params.model,
                request.identity.params.profile_scope,
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            (Some("opus".into()), Some(ProfileScope::Subagents)),
            (Some("sonnet".into()), None),
        ]
    );
}

#[test]
fn flat_resume_names_a_profiled_pane_by_profile() {
    let saved = AgentState {
        name: Some("brave-fox".into()),
        profile: Some("brainstormer".to_owned()),
        ..agent("claude", "saved", "/code/project", 0)
    };
    let plan = plan_profiled(saved, &profiles("brainstormer", profile("claude")));
    assert_eq!(
        plan.tabs[0].layout.columns[0].panes[0].name.as_deref(),
        Some("brainstormer (@brave-fox)")
    );
}

#[test]
fn flat_resume_keeps_a_loop_origin_in_the_pane_title() {
    let saved = AgentState {
        name: Some("brave-fox".into()),
        profile: Some("coder".into()),
        automation: Some(crate::agents::Automation::Loop),
        ..agent("claude", "saved", "/code/project", 0)
    };
    let plan = plan_profiled(saved, &profiles("coder", profile("claude")));
    let title = plan.tabs[0].layout.columns[0].panes[0]
        .name
        .as_ref()
        .unwrap();
    assert_eq!(title.as_str(), "loop · coder (@brave-fox)");
    assert_eq!(
        title.lead(),
        Some((
            crate::pane::PaneTitleOrigin::Automation,
            "loop",
            " · coder (@brave-fox)"
        ))
    );
}

#[test]
fn flat_resume_keeps_a_workflow_origin_in_the_pane_title() {
    let saved = AgentState {
        name: Some("brave-fox".into()),
        profile: Some("coder".into()),
        automation: Some(crate::agents::Automation::Workflow {
            workflow: "nightly".into(),
            step: "build".into(),
            depth: None,
            tier: None,
        }),
        ..agent("claude", "saved", "/code/project", 0)
    };
    let plan = plan_profiled(saved, &profiles("coder", profile("claude")));
    let title = plan.tabs[0].layout.columns[0].panes[0]
        .name
        .as_ref()
        .unwrap();
    assert_eq!(title.as_str(), "nightly · build (@brave-fox)");
    assert_eq!(
        title.lead(),
        Some((
            crate::pane::PaneTitleOrigin::Automation,
            "nightly",
            " · build (@brave-fox)"
        ))
    );
}

#[test]
fn flat_resume_keeps_the_profile_pane_name_when_posture_degrades() {
    let saved = AgentState {
        name: Some("brave-fox".into()),
        profile: Some("brainstormer".to_owned()),
        ..agent("claude", "saved", "/code/project", 0)
    };
    let plan = plan(&[saved]);
    assert!(
        plan.warnings
            .iter()
            .any(|warning| warning.contains("no longer resolves"))
    );
    assert_eq!(
        plan.tabs[0].layout.columns[0].panes[0].name.as_deref(),
        Some("brainstormer (@brave-fox)")
    );
}

#[test]
fn flat_resume_names_an_unprofiled_pane_by_kind() {
    let plan = plan(&[agent("claude", "saved", "/code/project", 0)]);
    assert_eq!(
        plan.tabs[0].layout.columns[0].panes[0].name.as_deref(),
        Some("claude")
    );
}

#[test]
fn flat_resume_names_each_pane_by_its_identity() {
    for (profile_age, bare_age, expected) in [
        (1, 10, ["brainstormer (@brave-fox)", "claude"]),
        (10, 1, ["claude", "brainstormer (@brave-fox)"]),
    ] {
        let saved = AgentState {
            name: Some("brave-fox".into()),
            profile: Some("brainstormer".to_owned()),
            ..agent("claude", "profiled", "/code/project", profile_age)
        };
        let plan = plan_resume(
            &[saved, agent("claude", "bare", "/code/project", bare_age)],
            &BTreeSet::new(),
            ctx(2, None, &profiles("brainstormer", profile("claude"))),
            |_| true,
            |_| true,
        );
        assert_eq!(plan.tabs.len(), 2);
        let names: Vec<_> = plan
            .tabs
            .iter()
            .map(|tab| {
                let panes = &tab.layout.columns[0].panes;
                assert_eq!(panes.len(), 1);
                panes[0].name.as_deref()
            })
            .collect();
        assert_eq!(names, [Some(expected[0]), Some(expected[1])]);
    }
}

#[test]
fn provider_resume_adopts_one_session_with_profile_login_and_handle() {
    for kind in ["claude", "codex"] {
        let cwd = tempfile::tempdir().unwrap();
        let observation = LocalSessionObservation {
            kind: AgentKind::new_unchecked(kind),
            login: Some("work".parse().unwrap()),
            session_id: "native-session".into(),
            workspace: cwd.path().to_path_buf(),
            transcript_path: PathBuf::from("/account/transcript.jsonl"),
            created_at: Timestamp::UNIX_EPOCH,
            fresh_binding_at: None,
            first_event_at: None,
            last_activity: Timestamp::UNIX_EPOCH,
            projection: crate::agents::LocalSessionProjection::IdentityOnly,
        };
        let profiles = profiles("solo", profile(kind));
        let (name, plan, _) = plan_provider_resume(
            &observation,
            Some("solo"),
            &[],
            ctx(1, Some(Path::new("/repo")), &profiles),
            &SingleResumeOptions::default(),
        );
        assert_eq!(plan.tabs.len(), 1, "one flat resume tab");
        assert!(crate::agents::petname::valid_agent_name(&name));
        assert_eq!(
            plan.tabs[0].layout.columns[0].panes[0].name.as_deref(),
            Some(format!("solo (@{name})").as_str())
        );
        assert_eq!(plan.tabs[0].cwd, observation.workspace);
        let request = decode_exec_request(&first_argv(&plan.tabs[0]));
        assert_eq!(request.identity.name.as_deref(), Some(name.as_str()));
        assert_eq!(request.identity.params.profile.as_deref(), Some("solo"));
        assert_eq!(request.identity.params.login, observation.login);
        assert!(
            matches!(request.action, crate::harness::launch::ExecAction::Resume { session_id, .. } if session_id == observation.session_id.as_str())
        );
    }
}

#[test]
fn a_discovered_session_at_trunk_resumes_into_trunks_lane() {
    let root = tempfile::tempdir().unwrap();
    let mut observation = local_session("claude", "native", 1, 2);
    observation.workspace = root.path().to_path_buf();
    let profiles = no_profiles();
    let (_, plan, _) = plan_provider_resume(
        &observation,
        None,
        &[],
        ctx(1, Some(root.path()), &profiles),
        &SingleResumeOptions::default(),
    );
    assert_eq!(plan.tabs[0].label, "claude");
    let request = decode_exec_request(&first_argv(&plan.tabs[0]));
    assert_eq!(
        request.identity.params.lane,
        Some(crate::ids::Lane::own(
            crate::ids::LaneHome::Trunk,
            root.path().display().to_string()
        ))
    );
}

#[test]
fn one_ended_solo_session_can_resume_in_place() {
    let mut saved = agent("codex", "saved", "/code/project", 0);
    saved.ended_at = Some(saved.last_seen);
    let profiles = no_profiles();
    let plan = plan_resume(
        &[saved],
        &BTreeSet::new(),
        ResumeContext {
            in_place: true,
            ..ctx(1, Some(Path::new("/code/project")), &profiles)
        },
        |_| true,
        |_| true,
    );
    assert_eq!(plan.tabs.len(), 1);
    let request = decode_exec_request(&first_argv(&plan.tabs[0]));
    assert!(!request.close_pane_on_exit);
}

#[test]
fn resumes_root_agents_most_recent_first() {
    let agents = vec![
        agent("codex", "c1", "/code/query-engine", 30),
        agent("claude", "a1", "/code/qe-feature", 5),
    ];
    let plan = plan(&agents);
    assert!(plan.skipped.is_empty());
    assert_eq!(plan.tabs.len(), 2);
    // Most-recently-active leads (the focus target).
    assert_eq!(plan.tabs[0].label, "claude");
    // Wrapper argv: the pane funnels through `rimz agents exec`, which
    // injects launch env before spawning the adapter's resume argv.
    assert_eq!(
        single_column(&plan.tabs[0]),
        vec![exec_resume("claude", "a1")]
    );
    assert_eq!(plan.tabs[0].cwd, PathBuf::from("/code/qe-feature"));
    assert_eq!(plan.tabs[1].label, "codex");
    assert_eq!(
        single_column(&plan.tabs[1]),
        vec![exec_resume("codex", "c1")]
    );
    assert_eq!(
        plan.resumed,
        [
            (AgentKind::new_unchecked("claude"), "a1".into()),
            (AgentKind::new_unchecked("codex"), "c1".into()),
        ]
        .into_iter()
        .collect()
    );
}

#[test]
fn resume_dedupes_by_pane_then_session_identity() {
    let paneless = |agent: AgentState| AgentState {
        pane: None,
        ..agent
    };
    let on_branch = |branch: &str, agent: AgentState| AgentState {
        worktree_branch: Some(branch.to_owned()),
        ..agent
    };
    let qe = "/code/query-engine";

    for (label, agents, expected, expected_labels) in [
        (
            "a relaunch on one pane keeps the newest stamp",
            vec![
                agent_on_pane("claude", "old", qe, 60, "terminal_4"),
                agent_on_pane("claude", "new", qe, 2, "terminal_4"),
            ],
            vec![exec_resume("claude", "new")],
            vec!["claude"],
        ),
        (
            "a branch checkout between the two does not leak a second pane",
            vec![
                on_branch("main", agent_on_pane("claude", "old", qe, 60, "terminal_4")),
                on_branch(
                    "feature",
                    agent_on_pane("claude", "new", qe, 2, "terminal_4"),
                ),
            ],
            vec![exec_resume("claude", "new")],
            vec!["claude"],
        ),
        (
            "two same-kind agents on distinct panes both survive",
            vec![
                agent_on_pane("claude", "a1", qe, 5, "terminal_4"),
                agent_on_pane("claude", "a2", qe, 9, "terminal_5"),
                agent("codex", "c1", qe, 12),
            ],
            vec![
                exec_resume("claude", "a1"),
                exec_resume("claude", "a2"),
                exec_resume("codex", "c1"),
            ],
            vec!["claude", "claude", "codex"],
        ),
        (
            "paneless records dedupe on provider session identity",
            vec![
                paneless(agent("claude", "same", qe, 60)),
                paneless(agent("claude", "same", qe, 2)),
            ],
            vec![exec_resume("claude", "same")],
            vec!["claude"],
        ),
    ] {
        let plan = plan(&agents);
        assert_eq!(plan.tabs.len(), expected.len(), "{label}");
        let labels: Vec<&str> = plan.tabs.iter().map(|tab| tab.label.as_str()).collect();
        assert_eq!(labels, expected_labels, "{label}");
        // Each surviving agent gets its own single-pane tab, freshest first.
        let argvs: Vec<Vec<String>> = plan
            .tabs
            .iter()
            .map(|tab| {
                let panes = single_column(tab);
                assert_eq!(panes.len(), 1, "{label}");
                panes.into_iter().next().unwrap()
            })
            .collect();
        assert_eq!(argvs, expected, "{label}");
        // A superseded relaunch is dropped silently, never reported as a skip.
        assert!(plan.skipped.is_empty(), "{label}");
    }
}

/// A candidate that cannot be seeded is reported, never silently dropped: a
/// skip carries its reason, and a vanished worktree instead yields a durable
/// end trace so the agent leaves the next candidate set.
#[test]
fn resume_reports_why_a_candidate_was_not_seeded() {
    let provisional = "launch_019f2cecea067320b667c5946d266e64";

    for (label, agent, on_disk, redeemable, skipped, to_end) in [
        (
            "a provisional launch placeholder is not a provider session",
            agent("codex", provisional, "/code/pets-l", 4),
            true,
            true,
            vec![ResumeSkip {
                label: "codex:pets-l".to_owned(),
                reason: ResumeSkipReason::SessionNotRecorded,
            }],
            vec![],
        ),
        (
            "a provisional placeholder of a kind with no resume CLI",
            agent("ghost", provisional, "/code/pets-g", 4),
            true,
            true,
            vec![ResumeSkip {
                label: "ghost:pets-g".to_owned(),
                reason: ResumeSkipReason::NoResumeSupport,
            }],
            vec![],
        ),
        (
            "a session the provider cannot reopen plans fresh instead",
            AgentState {
                root_lane: true,
                lane: Some(crate::ids::Lane::own(
                    crate::ids::LaneHome::Trunk,
                    "/code/query-engine",
                )),
                ..agent("claude", "a1", "/code/query-engine", 1)
            },
            true,
            false,
            vec![ResumeSkip {
                label: "claude:root".to_owned(),
                reason: ResumeSkipReason::NoConversation,
            }],
            vec![],
        ),
        (
            "a vanished worktree ends the session rather than skipping it",
            agent("claude", "a1", "/code/gone", 1),
            false,
            true,
            vec![],
            vec![(AgentKind::new_unchecked("claude"), "a1".into())],
        ),
    ] {
        let plan = plan_with(
            &[agent],
            crate::config::ResumeConfig::default().max,
            None,
            |_| on_disk,
            |_| redeemable,
        );

        assert!(plan.tabs.is_empty(), "{label}");
        assert_eq!(plan.skipped, skipped, "{label}");
        assert_eq!(plan.agents_to_end, to_end, "{label}");
    }
}

#[test]
fn caps_and_reports_the_overflow() {
    let agents = vec![
        agent("claude", "a1", "/code/wt-1", 5),
        agent("claude", "a2", "/code/wt-2", 10),
    ];
    let plan = plan_capped(&agents, 1);
    assert_eq!(plan.tabs.len(), 1);
    // The freshest survives the cap; the older overflows.
    assert_eq!(
        single_column(&plan.tabs[0]),
        vec![exec_resume("claude", "a1")]
    );
    assert_eq!(plan.skipped.len(), 1);
    assert_eq!(plan.skipped[0].reason, ResumeSkipReason::OverCap);
    assert_eq!(
        plan.resumed,
        [(AgentKind::new_unchecked("claude"), "a1".into())]
            .into_iter()
            .collect()
    );
}

#[test]
fn filters_subagents_and_ended_candidates_but_resumes_paneless_roots() {
    let child = AgentState {
        parent_agent_id: Some("parent".into()),
        ..agent("claude", "kid", "/code/query-engine", 1)
    };
    // A rebirth boundary retires the pane stamp, but durable provider identity
    // keeps the root session resumable.
    let paneless = AgentState {
        pane: None,
        ..agent("claude", "paneless", "/code/query-engine", 1)
    };
    let ended: BTreeSet<(AgentKind, AgentSessionId)> =
        [(AgentKind::new_unchecked("claude"), "ended".into())]
            .into_iter()
            .collect();
    let plan = plan_excluding(
        &[
            child,
            paneless,
            agent("claude", "ended", "/code/query-engine", 1),
        ],
        &ended,
    );
    assert_eq!(plan.tabs.len(), 1);
    assert_eq!(
        single_column(&plan.tabs[0]),
        vec![exec_resume("claude", "paneless")]
    );
    assert!(plan.skipped.is_empty());
}

#[test]
fn flat_resume_never_plans_a_launched_child() {
    let launched = AgentState {
        parent_agent_id: Some("parent".into()),
        parent_agent_kind: Some(AgentKind::new_unchecked("codex")),
        launch_depth: Some(1),
        ..agent("claude", "child", "/code/query-engine", 1)
    };

    let plan = plan(&[launched]);

    assert!(plan.tabs.is_empty());
    assert!(plan.skipped.is_empty());
}

#[test]
fn resumed_peer_keeps_its_launch_generation_without_a_parent() {
    let peer = AgentState {
        launch_depth: Some(2),
        ..agent("claude", "peer", "/code/query-engine", 1)
    };

    let plan = plan(&[peer]);

    assert_eq!(plan.tabs.len(), 1);
    let request = decode_exec_request(&single_column(&plan.tabs[0])[0]);
    assert_eq!(request.identity.launch_id.as_deref(), Some("peer"));
    assert_eq!(request.identity.params.parent_agent_id, None);
    assert_eq!(request.identity.params.parent_agent_kind, None);
    assert_eq!(request.identity.params.launch_depth, Some(2));
}

#[test]
fn reborn_tabs_with_the_same_basename_keep_their_cwds_and_fresh_labels() {
    let agents = vec![
        agent("claude", "a1", "/work/repoA/main", 5),
        agent("codex", "c1", "/work/repoB/main", 9),
    ];
    let plan = plan(&agents);

    assert_eq!(plan.tabs.len(), 2);
    assert_eq!(plan.tabs[0].cwd, PathBuf::from("/work/repoA/main"));
    assert_eq!(plan.tabs[0].label, "claude");
    assert_eq!(
        single_column(&plan.tabs[0]),
        vec![exec_resume("claude", "a1")]
    );
    assert_eq!(plan.tabs[1].cwd, PathBuf::from("/work/repoB/main"));
    assert_eq!(plan.tabs[1].label, "codex");
    assert_eq!(
        single_column(&plan.tabs[1]),
        vec![exec_resume("codex", "c1")]
    );
}

#[test]
fn build_label_prefers_channel_over_worktree_dir() {
    let cwd = Path::new("/code/query-engine");
    assert_eq!(build_label("codex", None, cwd), "codex:query-engine");
    assert_eq!(build_label("codex", Some("design"), cwd), "codex:design");
}

fn design_lane(home: crate::ids::LaneHome, checkout: &str) -> crate::ids::Lane {
    crate::ids::Lane::own(home, checkout).named("design".parse().expect("lane name"))
}

#[test]
fn resume_tab_labels_and_replayed_channel() {
    for (label, agent, project_root, tab_label, lane, team) in [
        (
            "no lane pin uses the short agent label",
            agent("codex", "c1", "/code/query-engine", 1),
            None,
            "codex",
            None,
            None,
        ),
        (
            "an explicit channel names the tab and is replayed",
            in_lane(
                AgentState {
                    lane: Some(design_lane(
                        crate::ids::LaneHome::Trunk,
                        "/code/query-engine",
                    )),
                    ..agent("codex", "c1", "/code/query-engine", 1)
                },
                "design",
            ),
            None,
            "#design",
            Some("design"),
            None,
        ),
        (
            "a team checkout beside the project root carries its own lane, unnamed",
            AgentState {
                lane: Some(checkout_lane("/code/project-wt/auth")),
                ..team_agent("claude", "planner", "planner", "/code/project-wt/auth", 1)
            },
            Some(Path::new("/code/project")),
            "#auth",
            Some("auth"),
            Some("forge"),
        ),
    ] {
        let plan = plan_with(
            &[agent],
            crate::config::ResumeConfig::default().max,
            project_root,
            |_| true,
            |_| true,
        );

        assert_eq!(plan.tabs[0].label, tab_label, "{label}");
        let request = decode_exec_request(&first_argv(&plan.tabs[0]));
        assert_eq!(
            request
                .identity
                .params
                .lane
                .as_ref()
                .map(|lane| lane.routing_name().to_string())
                .as_deref(),
            lane,
            "{label}"
        );
        assert_eq!(request.identity.params.team.as_deref(), team, "{label}");
    }
}

#[test]
fn flat_resume_tab_env_pins_cwd_and_the_replayed_channel() {
    let project_root = Path::new("/code/project");
    for (label, agent, tab_label, channel) in [
        (
            "an explicit channel is pinned and replayed",
            in_lane(
                AgentState {
                    lane: Some(design_lane(
                        crate::ids::LaneHome::Worktree,
                        "/code/project-wt/auth",
                    )),
                    ..agent("codex", "c1", "/code/project-wt/auth", 1)
                },
                "design",
            ),
            "#design",
            Some("design"),
        ),
        (
            "a trunk tab uses its short agent label and states an empty channel",
            AgentState {
                lane: Some(crate::ids::Lane::own(
                    crate::ids::LaneHome::Trunk,
                    "/code/project",
                )),
                ..agent("codex", "c1", "/code/project", 1)
            },
            "codex",
            None,
        ),
    ] {
        let plan = plan_with(
            std::slice::from_ref(&agent),
            crate::config::ResumeConfig::default().max,
            Some(project_root),
            |_| true,
            |_| true,
        );

        let tab = &plan.tabs[0];
        assert_eq!(tab.label, tab_label, "{label}");
        let request = decode_exec_request(&first_argv(tab));
        assert_eq!(
            request
                .identity
                .params
                .lane
                .as_ref()
                .and_then(crate::ids::Lane::pin_name)
                .as_ref()
                .map(crate::ids::LaneName::as_str),
            channel,
            "{label}"
        );
        assert_eq!(
            tab.env,
            crate::workspace::pane_pin_env(&WORKSPACE, project_root, &tab.cwd, channel),
            "{label}"
        );
        assert_eq!(
            tab.env
                .get(crate::workspace::ENV_WORKTREE_PATH)
                .map(String::as_str),
            agent.worktree_path.as_deref(),
            "{label}"
        );
        assert_eq!(
            tab.env
                .get(crate::workspace::ENV_CHANNEL)
                .map(String::as_str),
            Some(channel.unwrap_or_default()),
            "{label}"
        );
    }
}

#[test]
fn flat_resume_replays_every_durable_identity_field() {
    let agent = in_lane(
        AgentState {
            name: Some("swift-otter".to_owned()),
            name_explicit: true,
            launch_id: Some("launch_a1".into()),
            profile: Some("claude-planner".to_owned()),
            role: Some("planner".to_owned()),
            team: Some("forge".to_owned()),
            launch_group: Some("launch_group_1".to_owned()),
            launch_ordinal: Some(2),
            lane: Some(design_lane(crate::ids::LaneHome::Trunk, "/code/qe")),
            launch_depth: Some(1),
            ..agent("claude", "a1", "/code/qe", 1)
        },
        "design",
    );

    let plan = plan(&[agent]);
    let request = decode_exec_request(&first_argv(&plan.tabs[0]));
    assert_eq!(request.identity.name.as_deref(), Some("swift-otter"));
    assert!(request.identity.name_explicit);
    assert_eq!(request.identity.launch_id.as_deref(), Some("launch_a1"));
    let params = request.identity.params;
    assert_eq!(params.profile.as_deref(), Some("claude-planner"));
    assert_eq!(params.role.as_deref(), Some("planner"));
    assert_eq!(params.team.as_deref(), Some("forge"));
    assert_eq!(params.launch_group.as_deref(), Some("launch_group_1"));
    assert_eq!(params.launch_ordinal, Some(2));
    assert_eq!(
        params.lane,
        Some(design_lane(crate::ids::LaneHome::Trunk, "/code/qe"))
    );
    assert_eq!(params.launch_depth, Some(1));
}

#[test]
fn resume_command_binds_the_run_it_carries_with_its_exit_policy() {
    let agent = agent("claude", "a1", "/code/qe", 1);
    let mut identity = crate::harness::plan::ResumeLaunchIdentity::from(&agent);
    let command = |identity: &crate::harness::plan::ResumeLaunchIdentity| {
        let argv = crate::harness::plan::resume_command(
            Path::new(RIMZ_BIN),
            &RUNTIME,
            identity,
            &crate::harness::plan::ResumeLaunchPosture::default(),
            false,
            None,
        )
        .unwrap();
        let request = decode_exec_request(&argv);
        (
            request.run_id,
            request.close_pane_on_exit,
            request.exit_on_run_completion,
            request.result_file,
        )
    };
    assert_eq!(command(&identity), (None, false, false, None));
    let run_id = crate::ids::RunId::new();
    identity.run = Some(crate::harness::plan::CarriedRun {
        run_id: run_id.clone(),
        cleanup: true,
        result_file: Some("/state/step.output".into()),
    });
    assert_eq!(
        command(&identity),
        (
            Some(run_id.clone()),
            true,
            true,
            Some("/state/step.output".into())
        )
    );
    identity.run.as_mut().unwrap().cleanup = false;
    let (_, close_pane, exit_on_completion, _) = command(&identity);
    assert_eq!(
        (close_pane, exit_on_completion),
        (false, false),
        "a run whose pane outlives it"
    );
}

#[test]
fn resume_command_replays_launch_identity() {
    // A reborn agent re-stamps its durable launch identity, so it answers
    // to `@<profile>` and `@<role>` again after a mux rebirth.
    let agent = AgentState {
        name: Some("swift-otter".to_owned()),
        profile: Some("claude-planner".to_owned()),
        role: Some("planner".to_owned()),
        team: Some("forge".to_owned()),
        launch_group: Some("launch_group_1".to_owned()),
        launch_ordinal: Some(2),
        isolation: Some(crate::config::Isolation::Host),
        epoch: 3,
        ..agent("claude", "a1", "/code/qe", 1)
    };
    let argv = crate::harness::plan::resume_command(
        Path::new(RIMZ_BIN),
        &RUNTIME,
        &crate::harness::plan::ResumeLaunchIdentity::from(&agent),
        &crate::harness::plan::ResumeLaunchPosture::default(),
        true,
        None,
    )
    .unwrap();
    assert_eq!(&argv[..4], [RIMZ_BIN, "agents", "exec", "claude"]);
    let request = decode_exec_request(&argv);
    assert_eq!(
        request.action,
        crate::harness::launch::ExecAction::Resume {
            session_id: "a1".to_owned(),
            extra_args: Vec::new(),
        }
    );
    assert!(request.close_pane_on_exit);
    assert_eq!(request.identity.name.as_deref(), Some("swift-otter"));
    assert_eq!(
        request.identity.launch_id.as_deref(),
        Some("a1"),
        "pre-launch-id rows seed a stable identity from the provider session"
    );
    assert_eq!(
        request.identity.params.profile.as_deref(),
        Some("claude-planner")
    );
    assert_eq!(request.identity.params.role.as_deref(), Some("planner"));
    assert_eq!(request.identity.params.team.as_deref(), Some("forge"));
    assert_eq!(
        request.identity.params.launch_group.as_deref(),
        Some("launch_group_1")
    );
    assert_eq!(request.identity.params.launch_ordinal, Some(2));
    assert_eq!(
        request.identity.params.isolation,
        Some(crate::config::Isolation::Host)
    );
    assert_eq!(
        request.identity.params.epoch,
        Some(3),
        "a resume outside the swap routine keeps its row's epoch"
    );
}

/// A recorded transcript is the provider's own answer: require it to exist and
/// carry content. A record without one defers to the adapter, which reads the
/// store the resume would open; the store probe itself is covered in the
/// adapter that owns it. Adapters that keep no inspectable store abstain, and
/// an agent with no worktree leaves nothing for one to resolve — both stay
/// resumable.
#[test]
fn resume_session_present_requires_a_redeemable_conversation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let present = dir.path().join("present.jsonl");
    std::fs::write(&present, "{}\n").expect("write transcript");
    let empty = dir.path().join("empty.jsonl");
    std::fs::write(&empty, "").expect("write empty transcript");
    let missing = dir.path().join("missing.jsonl");

    let recorded = |path: &Path| AgentState {
        transcript_path: Some(path.to_string_lossy().into_owned()),
        ..agent("claude", "a1", "/repo", 0)
    };

    for (label, agent, expected) in [
        (
            "a written transcript is redeemable",
            recorded(&present),
            true,
        ),
        ("a missing transcript is not", recorded(&missing), false),
        ("an empty transcript is not", recorded(&empty), false),
        (
            "a directory is not a transcript",
            recorded(dir.path()),
            false,
        ),
        (
            "no transcript and no worktree leaves nothing to probe",
            agent("claude", "06e78f43-ecc1-486b-b50d-3c1f7770a5ae", "", 0),
            true,
        ),
        (
            "an adapter without an inspectable store abstains",
            agent("opencode", "ses_abc", "/repo", 0),
            true,
        ),
    ] {
        assert_eq!(resume_session_present(&agent), expected, "{label}");
    }
}

#[cfg(unix)]
#[test]
fn a_transcript_that_cannot_be_read_is_not_a_lost_conversation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let unreadable = dir.path().join("loop.jsonl");
    std::os::unix::fs::symlink(&unreadable, &unreadable).expect("symlink loop");
    assert!(resume_session_present(&AgentState {
        transcript_path: Some(unreadable.to_string_lossy().into_owned()),
        ..agent("claude", "a1", "/repo", 0)
    }));
}

#[test]
fn skips_an_undeclared_account_and_resumes_declared_sessions_on_their_own_accounts() {
    let personal = AgentState {
        login: Some("personal".parse().expect("login name")),
        ..agent("claude", "a1", "/code/qe", 5)
    };
    let work = AgentState {
        login: Some("work".parse().expect("login name")),
        ..agent("claude", "a2", "/code/qe-feature", 10)
    };
    let gone = AgentState {
        login: Some("removed".parse().expect("login name")),
        name: Some("old-fox".to_owned()),
        ..agent("claude", "a3", "/code/qe-old", 1)
    };
    let accounts = claude_accounts("standalone");

    let plan = plan_resume(
        &[personal, work, gone],
        &BTreeSet::new(),
        ResumeContext {
            accounts: &accounts,
            ..ctx(
                crate::config::ResumeConfig::default().max,
                None,
                &no_profiles(),
            )
        },
        |_| true,
        |_| true,
    );

    assert_eq!(
        plan.skipped,
        [ResumeSkip {
            label: "claude:qe-old".to_owned(),
            reason: ResumeSkipReason::AccountUnavailable,
        }]
    );
    assert_eq!(plan.warnings.len(), 1);
    assert!(
        plan.warnings[0].contains("removed")
            && plan.warnings[0].contains("rimz accounts add claude removed")
            && !plan.warnings[0].contains("--account")
            && !plan.warnings[0].contains("accounts use"),
        "{}",
        plan.warnings[0]
    );
    assert_eq!(plan.tabs.len(), 2);
    let requests: BTreeMap<_, _> = plan
        .tabs
        .iter()
        .map(|tab| {
            let req = decode_exec_request(&first_argv(tab));
            let crate::harness::launch::ExecAction::Resume { session_id, .. } = &req.action else {
                panic!("expected resume: {:?}", req.action);
            };
            (session_id.to_string(), req)
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    crate::harness::launch_plan::testkit::assert_claude_stamped_home(
        &requests["a1"],
        dir.path(),
        Some("personal"),
    );
    crate::harness::launch_plan::testkit::assert_claude_stamped_home(
        &requests["a2"],
        dir.path(),
        Some("work"),
    );
}

#[test]
fn resumes_a_shared_pool_session_on_its_own_recorded_account() {
    let accounts = claude_accounts("shared");
    for stamp in [Some("work"), None, Some("personal")] {
        let session = AgentState {
            login: stamp.map(|name| name.parse().expect("login name")),
            ..agent("claude", "a1", "/code/qe", 5)
        };

        let plan = plan_resume(
            &[session],
            &BTreeSet::new(),
            ResumeContext {
                accounts: &accounts,
                ..ctx(
                    crate::config::ResumeConfig::default().max,
                    None,
                    &no_profiles(),
                )
            },
            |_| true,
            |_| true,
        );

        assert_eq!(plan.skipped, [], "{stamp:?}");
        let request = decode_exec_request(&first_argv(&plan.tabs[0]));
        assert!(
            matches!(&request.action, crate::harness::launch::ExecAction::Resume { session_id, .. } if session_id == "a1"),
            "{:?}",
            request.action
        );
        let expected = stamp.unwrap_or("default");
        assert_eq!(
            request.identity.params.login.unwrap_or_default().as_str(),
            expected,
            "{stamp:?} keeps its own stamp"
        );
    }
}

#[test]
fn relaunch_login_answers_by_history_pool() {
    let session = |stamp: Option<&str>| AgentState {
        login: stamp.map(|name| name.parse().expect("login name")),
        ..agent("claude", "a1", "/code/qe", 5)
    };
    let name = |raw: &str| -> crate::ids::LoginName { raw.parse().expect("login name") };
    let shared = claude_accounts("shared");
    let standalone = claude_accounts("standalone");

    // Without an explicit `--account`, every recorded session reopens on its own account.
    for (stamp, accounts, expected) in [
        (Some("work"), &shared, "work"),
        (None, &shared, "default"),
        (Some("work"), &standalone, "work"),
        (Some("personal"), &standalone, "personal"),
    ] {
        let login = relaunch_login(&session(stamp), None, true, accounts).unwrap();
        assert_eq!(login.name().as_str(), expected);
    }

    // Explicit `--account` on a resume checks the history pool.
    let answer = |stamp, explicit: &str, accounts: &crate::config::AccountsConfig| {
        let target = name(explicit);
        relaunch_login(&session(stamp), Some(&target), true, accounts)
            .map(|login| login.name().to_string())
            .map_err(|error| match error {
                RelaunchLoginErr::Mismatch(mismatch) => (
                    "mismatch",
                    mismatch.session_login.to_string(),
                    mismatch.requested_login.to_string(),
                ),
                RelaunchLoginErr::Account { message } => ("account", message, String::new()),
            })
    };

    assert_eq!(
        answer(Some("work"), "personal", &shared),
        Ok("personal".to_owned())
    );
    assert_eq!(answer(None, "work", &shared), Ok("work".to_owned()));
    assert_eq!(
        answer(Some("work"), "default", &shared),
        Ok("default".to_owned())
    );
    assert_eq!(
        answer(Some("work"), "work", &standalone),
        Ok("work".to_owned())
    );
    assert_eq!(
        answer(Some("work"), "personal", &standalone),
        Err(("mismatch", "work".to_owned(), "personal".to_owned()))
    );
    assert_eq!(
        answer(None, "work", &standalone),
        Err(("mismatch", "default".to_owned(), "work".to_owned()))
    );
    // An undeclared recorded or requested account fails with its declaration error.
    let err = relaunch_login(&session(Some("gone")), None, true, &shared).unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("gone")
            && text.contains("rimz accounts add claude gone")
            && !text.contains("--account")
            && !text.contains("accounts use"),
        "{text}"
    );
    assert!(matches!(
        relaunch_login(&session(Some("work")), Some(&name("gone")), true, &shared),
        Err(RelaunchLoginErr::Account { .. })
    ));

    // A fresh fallback resumes nothing, so explicit `--account` ignores the session pool.
    let fresh = relaunch_login(
        &session(Some("work")),
        Some(&name("personal")),
        false,
        &standalone,
    )
    .unwrap();
    assert_eq!(fresh.name().as_str(), "personal");

    // Pool-mismatch wording names both accounts and never mentions `accounts use`.
    let mut agent = session(Some("work"));
    agent.name = Some("coder".to_owned());
    let RelaunchLoginErr::Mismatch(mismatch) =
        relaunch_login(&agent, Some(&name("personal")), true, &standalone).unwrap_err()
    else {
        panic!("expected history pool mismatch")
    };
    assert_eq!(
        mismatch.to_string(),
        "@coder's session belongs to claude account `work`, and `personal` keeps its history \
         apart, so the session cannot resume there; pass an account that shares `work`'s history, \
         or `work` itself"
    );
}

#[test]
fn trunk_agents_plan_one_tab_each_labelled_by_profile_or_kind_and_worktree_lane_uses_channel() {
    let trunk_profiled = |id: &str, secs_ago: i64| {
        let mut state = agent("claude", id, "/repo", secs_ago);
        state.profile = Some("coder".to_owned());
        set_trunk(&mut state);
        state
    };
    let mut trunk_bare = agent("codex", "bare", "/repo", 40);
    set_trunk(&mut trunk_bare);
    let mut worktree = agent("claude", "wt", "/repo-wt/feature", 50);
    worktree.profile = Some("coder".to_owned());
    worktree.lane = Some(checkout_lane("/repo-wt/feature"));
    let mut named_trunk = agent("claude", "named", "/repo", 60);
    named_trunk.profile = Some("coder".to_owned());
    named_trunk.lane = Some(design_lane(crate::ids::LaneHome::Trunk, "/repo"));

    let profiles = profiles("coder", profile("claude"));
    let agents = [
        trunk_profiled("c1", 10),
        trunk_profiled("c2", 20),
        trunk_profiled("c3", 30),
        trunk_bare,
        worktree,
        named_trunk,
    ];
    let detailed = plan_resume_detailed(
        &agents,
        &BTreeSet::new(),
        ctx(10, Some(Path::new("/repo")), &profiles),
        |_| true,
        |_| true,
        |_| None,
    );
    let shapes: Vec<_> = detailed
        .tabs
        .iter()
        .map(|planned| {
            (
                planned.tab.label.as_str(),
                planned.tab.cwd.as_path(),
                planned.tab.layout.columns.len(),
                planned.tab.layout.columns[0].panes.len(),
                planned.pane_keys.len(),
            )
        })
        .collect();
    assert_eq!(
        shapes,
        [
            ("coder", Path::new("/repo"), 1, 1, 1),
            ("coder", Path::new("/repo"), 1, 1, 1),
            ("coder", Path::new("/repo"), 1, 1, 1),
            ("codex", Path::new("/repo"), 1, 1, 1),
            ("#feature", Path::new("/repo-wt/feature"), 1, 1, 1),
            ("#design", Path::new("/repo"), 1, 1, 1),
        ]
    );

    // `resume.max` counts panes, so it bounds flat tabs one for one.
    let capped = plan_resume_detailed(
        &agents[..3],
        &BTreeSet::new(),
        ctx(2, Some(Path::new("/repo")), &profiles),
        |_| true,
        |_| true,
        |_| None,
    );
    assert_eq!(capped.tabs.len(), 2);
    assert_eq!(capped.skipped.len(), 1);
    assert_eq!(capped.skipped[0].reason, ResumeSkipReason::OverCap);
}
