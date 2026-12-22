//! Lane resume: resolving a selector to a place, then focusing, splitting, or
//! restoring it — with native session discovery and recovery materialization.

use super::*;

#[test]
fn empty_dir_lane_listing_uses_checkout_instead_of_process_cwd() {
    for checkout in ["/repo", "/repo/feature"] {
        let mut agent = agent("claude", "searcher", "/rimz/empty/room/searcher", 1);
        agent.checkout = Some(checkout.to_owned());
        assert!(
            lane_summaries(std::slice::from_ref(&agent), |_| AgentLiveness::Dead).is_empty(),
            "a lane-less row is in no lane an address selects"
        );
        agent.lane = Some(checkout_lane(checkout));
        let lanes = lane_summaries(&[agent], |_| AgentLiveness::Dead);
        assert_eq!(lanes.len(), 1);
        assert_eq!(lanes[0].path, Path::new(checkout));
    }
}

#[test]
fn empty_dir_lane_resume_keeps_missing_process_cwd() {
    let mut closed = agent("claude", "searcher", "/empty/room/searcher", 1);
    closed.checkout = Some("/repo".into());
    set_trunk(&mut closed);
    let action = LaneCase::new(
        LaneResumeSelector::Scope("#root".into()),
        std::slice::from_ref(&closed),
    )
    .current_root("/repo")
    .path_exists(|path| path == Path::new("/repo"))
    .run();
    assert!(
        action.is_ok(),
        "missing empty-dir cwd must not skip the lane: {action:?}"
    );
    let action = action.unwrap();
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected restore")
    };
    let RecoveryEntry::Flat(tab) = &plan.recovery.entries[0] else {
        panic!("expected flat tab")
    };
    let request = decode_exec_request(&tab.tab.layout.columns[0].panes[0].argv);
    assert_eq!(
        request.worktree_path.as_deref(),
        Some(Path::new("/empty/room/searcher"))
    );
    assert_eq!(request.identity.params.checkout.as_deref(), Some("/repo"));
}

#[test]
fn mixed_lane_resume_uses_checkout_for_tab_and_each_panes_recorded_cwd() {
    let mut empty = agent("claude", "searcher", "/empty/room/searcher", 1);
    empty.checkout = Some("/repo".into());
    set_trunk(&mut empty);
    let mut ordinary = agent("claude", "coder", "/repo", 10);
    set_trunk(&mut ordinary);
    let agents = [empty, ordinary];
    let action = LaneCase::new(LaneResumeSelector::Scope("#root".into()), &agents)
        .current_root("/repo")
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected restore")
    };
    assert_eq!(plan.recovery.entries.len(), 2);
    for (entry, expected) in plan
        .recovery
        .entries
        .iter()
        .zip(["/empty/room/searcher", "/repo"])
    {
        let RecoveryEntry::Flat(tab) = entry else {
            panic!("expected flat tab")
        };
        assert_eq!(tab.tab.cwd, Path::new("/repo"));
        let panes = &tab.tab.layout.columns[0].panes;
        assert_eq!(panes.len(), 1);
        let request = decode_exec_request(&panes[0].argv);
        assert_eq!(
            request.worktree_path.as_deref().unwrap_or(&tab.tab.cwd),
            Path::new(expected)
        );
        if expected == "/repo" {
            assert!(
                request.worktree_path.is_none(),
                "ordinary resumes must not enter worktree drop-to-shell mode"
            );
        }
    }
}

#[test]
fn discovered_sessions_carry_the_account_they_were_discovered_under() {
    let mut observation = local_session("claude", "local", 1, 2);
    observation.login = Some("work".parse().expect("login name"));
    let candidate = ResumeCandidate::from_observation(&observation, None).unwrap();
    assert_eq!(
        candidate
            .identity
            .login
            .as_ref()
            .map(crate::ids::LoginName::as_str),
        Some("work")
    );
}

#[test]
fn discovered_lane_never_resumes_or_lists_recorded_children() {
    let agents = [child_agent(
        "claude",
        "child",
        "parent",
        "/repo-worktrees/docs",
        1,
    )];
    let worktrees = [lane_worktree("docs", "docs")];
    for selector in [
        LaneResumeSelector::Scope("docs".into()),
        LaneResumeSelector::List,
    ] {
        let result = LaneCase::new(selector.clone(), &agents)
            .worktrees(&worktrees)
            .discover(|_| vec![local_session("claude", "child", 1, 2)])
            .run();
        match selector {
            LaneResumeSelector::List => {
                let LaneResumeAction::List { lanes } = result.unwrap() else {
                    panic!("expected list")
                };
                assert!(lanes.is_empty());
            }
            _ => assert!(matches!(result, Err(LaneResumeError::Nothing { .. }))),
        }
    }
}

#[test]
fn discovered_lane_recovers_unbacked_root_without_recorded_child() {
    let agents = [
        agent("claude", "root", "/lane", 1),
        child_agent("claude", "child", "root", "/lane", 2),
    ];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .session_backed(|_| false)
        .discover(|_| {
            vec![
                local_session("claude", "root", 1, 2),
                local_session("claude", "child", 3, 4),
            ]
        })
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected restore")
    };
    assert_eq!(
        plan.recovery.resumed_keys(),
        BTreeSet::from([(
            AgentKind::new_unchecked("claude"),
            AgentSessionId::from("root")
        )])
    );
    assert!(plan.discovery_skipped().is_empty());
}

#[test]
fn discovered_lane_replays_recorded_root_labels_only_and_leaves_unrecorded_empty() {
    let expected_labels: BTreeSet<String> = ["acct:work", "heavy"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut root = agent("claude", "root", "/lane", 1);
    root.labels = expected_labels.clone();
    root.middleware = Some(Box::new(crate::agents::MiddlewareStamp::new(
        vec![crate::agents::MiddlewareFieldChange {
            field: "model".to_owned(),
            before: None,
            after: Some(crate::agents::MiddlewareValue::String("opus".to_owned())),
        }],
        vec!["prior".to_owned()],
    )));
    let agents = [root];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .session_backed(|_| false)
        .discover(|_| {
            vec![
                local_session("claude", "root", 1, 5),
                local_session("claude", "unrecorded", 2, 6),
            ]
        })
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected restore")
    };
    let mut by_session = std::collections::BTreeMap::new();
    for entry in &plan.recovery.entries {
        let RecoveryEntry::Flat(tab) = entry else {
            panic!("expected flat tab")
        };
        let request = decode_exec_request(&tab.tab.layout.columns[0].panes[0].argv);
        let crate::harness::launch::ExecAction::Resume { session_id, .. } = request.action else {
            panic!("expected resume exec action")
        };
        by_session.insert(session_id, request.identity.params);
    }
    assert_eq!(by_session.len(), 2);
    let root_params = by_session.get("root").expect("recorded root request");
    assert_eq!(root_params.labels, expected_labels);
    assert!(root_params.middleware.is_none());
    let unrecorded_params = by_session
        .get("unrecorded")
        .expect("unrecorded observation request");
    assert!(unrecorded_params.labels.is_empty());
    assert!(unrecorded_params.middleware.is_none());
}

#[test]
fn closed_lane_warns_when_its_team_cannot_restore() {
    let (mut teams, profiles, commands) = team_configs();
    teams.0.get_mut("forge").unwrap().roles[0].profile = "missing".into();
    let cause = crate::harness::spec::resolve_team("forge", &teams, &profiles, &commands)
        .unwrap_err()
        .to_string();
    let agents = [team_agent("claude", "planner", "planner", "/lane", 1)];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .restore(|| {
            Ok(LaneRestoreConfig::from_test_tables(
                teams,
                profiles,
                commands,
                crate::config::Selection::default(),
            ))
        })
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected closed restore");
    };
    assert_eq!(plan.recovery.resumed_keys().len(), 1);
    assert_eq!(plan.warnings().len(), 1);
    let warning = &plan.warnings()[0];
    for expected in ["forge", "#lane", &cause, "individual sessions"] {
        assert!(warning.contains(expected), "{warning}");
    }
}

#[test]
fn fresh_lane_refusal_explains_each_failed_team() {
    let root = tempfile::tempdir().unwrap();
    let (_, profiles, commands) = team_configs();
    let mut machine = crate::config::MachineConfig::default();
    machine.agents.profiles = profiles;
    machine.agents.commands = commands;
    for (path, message) in [
        (
            "/definitions/teams/forge.md",
            "team 'forge' role 'coder' selects unknown agent 'missing'; \
             team roles can select definitions from agents only",
        ),
        (
            "/definitions/teams/forge/TEAM.md",
            "duplicate team definition; keep one file",
        ),
    ] {
        machine
            .notices
            .failed_definitions
            .entry("forge".into())
            .or_default()
            .insert(path.into());
        machine
            .notices
            .definition_errors
            .push(crate::config::definitions::DefinitionErr {
                path: path.into(),
                message: message.into(),
                cause: crate::config::definitions::DefinitionCause::Invalid,
            });
    }
    let cause = machine.definition_failure_for("forge").unwrap();
    let agents = [
        team_agent("claude", "planner", "planner", "/lane", 1),
        AgentState {
            team: Some("retired".into()),
            ..team_agent("codex", "coder", "coder", "/lane", 2)
        },
    ];
    let error = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .fresh()
        .restore(|| {
            LaneRestoreConfig::load(&machine, root.path(), |_, _, _| None).map_err(|error| {
                LaneResumeError::RestoreConfig {
                    message: error.to_string(),
                }
            })
        })
        .run()
        .unwrap_err()
        .to_string();
    for expected in [
        &cause,
        "no definition for team `retired`",
        "#lane",
        "not relaunched",
        "rimz agents forge.planner -w lane",
        "rimz agents retired.coder -w lane",
    ] {
        assert!(error.contains(expected), "{error}");
    }
    assert!(!error.contains("no saved team"), "{error}");
    assert!(!error.contains("no definition for team `forge`"), "{error}");
    assert_eq!(error.matches(&cause).count(), 1, "{error}");
    assert!(
        error.contains(&format!(
            "cannot restore team `forge` in #lane: members are not relaunched\n{cause}\n\
             cannot restore team `retired`"
        )),
        "{error}"
    );
}

#[test]
fn fresh_lane_refuses_when_no_team_can_be_restored() {
    let agents = [
        AgentState {
            lane: Some(checkout_lane("/lane")),
            ..agent("opencode", "flat", "/lane", 1)
        },
        AgentState {
            lane: Some(checkout_lane("/lane")),
            profile: Some("land~triager".to_owned()),
            ..agent("claude", "embedded", "/lane", 2)
        },
    ];
    let error = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .fresh()
        .run()
        .expect_err("fresh needs a restorable team")
        .to_string();
    assert!(
        error.contains("no restorable team in '#lane' to relaunch fresh"),
        "{error}"
    );
    assert!(error.contains("rimz agents opencode -w lane"), "{error}");
    assert!(!error.contains("triager"), "{error}");
}

#[test]
fn fresh_lane_relaunch_specs_are_distinct_and_preserve_place() {
    for (path, channel, command) in [
        ("/lane", None, "rimz agents opencode -w lane"),
        ("/repo", Some("docs"), "rimz agents opencode --channel docs"),
        ("/repo", None, "rimz agents opencode"),
    ] {
        let mut agents = [
            agent("opencode", "old", path, 1),
            agent("opencode", "new", path, 2),
        ];
        for agent in &mut agents {
            match channel {
                Some(channel) => set_lane(agent, channel),
                None if path == "/repo" => set_trunk(agent),
                None => agent.lane = Some(checkout_lane(path)),
            }
        }
        let selector = LaneResumeSelector::Scope(channel.map_or_else(
            || {
                if path == "/repo" {
                    "#root".to_owned()
                } else {
                    "#lane".to_owned()
                }
            },
            |channel| format!("#{channel}"),
        ));
        let error = LaneCase::new(selector, &agents)
            .current_root(path)
            .fresh()
            .run()
            .unwrap_err();
        let LaneResumeError::FreshNoTeam { specs, .. } = error else {
            panic!("expected no team, got {error:?}")
        };
        assert_eq!(specs, vec![command], "{path} {channel:?}");
    }
}

#[test]
fn fresh_lane_rebuilds_team_and_skips_flat_roots() {
    let (teams, profiles, commands) = team_configs();
    let mut planner = team_agent("claude", "planner", "planner", "/lane", 1);
    planner.login = Some("old".parse().unwrap());
    let agents = [
        planner,
        team_agent("codex", "coder", "coder", "/lane", 2),
        agent("opencode", "flat", "/lane", 3),
        child_agent("opencode", "child", "planner", "/lane", 4),
    ];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .fresh()
        .session_backed(|_| false)
        .restore(|| {
            Ok(LaneRestoreConfig::from_test_tables(
                teams,
                profiles,
                commands,
                crate::config::Selection::default(),
            ))
        })
        .run()
        .expect("fresh does not require saved conversations or matching accounts");
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected fresh restore");
    };
    let [RecoveryEntry::Team(team)] = plan.recovery.entries.as_slice() else {
        panic!("only the team returns");
    };
    assert_eq!(team.cohort.seeds, vec![CohortSeed::Fresh; 2]);
    let built_requests: Vec<_> = team
        .layout
        .agent_cells()
        .map(|cell| refill_seat_request(cell, &ResumeOverrides::default()))
        .collect();
    assert_eq!(
        built_requests,
        vec![
            crate::harness::seat::SeatRequest::for_profile("claude-plan"),
            crate::harness::seat::SeatRequest::for_profile("codex-code"),
        ]
    );
    assert!(plan.recovery.resumed_keys().is_empty());
    assert_eq!(plan.skipped().len(), 1);
    assert!(
        plan.skipped()[0]
            .reason
            .label()
            .contains("rimz agents opencode -w lane")
    );
    assert_eq!(
        plan.preflight_kinds
            .iter()
            .map(AgentKind::as_str)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["claude", "codex"])
    );
}

#[test]
fn fresh_lane_refuses_live_members_and_discovered_only_lanes() {
    let mut root = agent("claude", "root", "/lane", 1);
    root.name = Some("planner".to_owned());
    root.name_explicit = true;
    let agents = [root, agent("codex", "closed", "/lane", 2)];
    for partial in [true, false] {
        let error = LaneCase::new(LaneResumeSelector::Current, &agents)
            .current_root("/lane")
            .fresh()
            .liveness(move |agent| {
                if !partial || agent.agent_id.as_str() == "root" {
                    live(agent)
                } else {
                    dead(agent)
                }
            })
            .run()
            .expect_err("fresh must not duplicate live roles")
            .to_string();
        assert!(error.contains("@planner"), "{error}");
        assert!(error.contains("rimz agents stop"), "{error}");
        assert!(error.contains("without --fresh"), "{error}");
    }
    let worktrees = [lane_worktree("docs", "docs")];
    let error = LaneCase::new(LaneResumeSelector::Scope("docs".into()), &[])
        .worktrees(&worktrees)
        .fresh()
        .discover(|_| vec![local_session("claude", "native", 1, 2)])
        .run()
        .expect_err("native sessions have no saved team shape")
        .to_string();
    assert!(error.contains("without --fresh"), "{error}");
}

#[test]
fn fresh_lane_materializes_new_team_launches() {
    let dir = tempfile::tempdir().unwrap();
    let lane = dir.path().to_str().unwrap();
    let (teams, profiles, commands) = team_configs();
    let mut agents = [
        team_agent("claude", "planner", "planner", lane, 1),
        team_agent("codex", "coder", "coder", lane, 2),
    ];
    for agent in &mut agents {
        set_lane(agent, "saved-channel");
    }
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root(lane)
        .fresh()
        .restore(|| {
            Ok(LaneRestoreConfig::from_test_tables(
                teams,
                profiles,
                commands,
                crate::config::Selection::default(),
            ))
        })
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected fresh restore");
    };
    let workspace = crate::ids::WorkspaceId::from_project_root(dir.path());
    let paths = crate::disk::paths::StatePaths::under(workspace.clone(), &dir.path().join("state"))
        .unwrap();
    let runtime =
        crate::disk::paths::RuntimePaths::under(workspace, &dir.path().join("runtime")).unwrap();
    let store = Store::open(paths, runtime).unwrap();
    let materialized = plan.materialize(&store, "rimz-test").unwrap().resume;
    assert_eq!(materialized.team_launches.len(), 1);
    assert_eq!(materialized.team_launches[0].tab, 0);
    assert_eq!(materialized.team_launches[0].batch.identities().len(), 2);
    let tabs = materialized.tabs;
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].pane_count(), 2);
    assert_eq!(tabs[0].cwd, Path::new(lane));
    assert_eq!(
        tabs[0].env.get(crate::workspace::ENV_WORKTREE_PATH),
        Some(&lane.to_owned())
    );
    assert_eq!(
        tabs[0]
            .env
            .get(crate::workspace::ENV_CHANNEL)
            .map(String::as_str),
        Some("saved-channel")
    );
    for (pane, role) in tabs[0]
        .layout
        .columns
        .iter()
        .flat_map(|column| &column.panes)
        .zip(["planner", "coder"])
    {
        let request = decode_exec_request(&pane.argv);
        assert!(matches!(
            request.action,
            crate::harness::launch::ExecAction::Launch { .. }
        ));
        assert_eq!(request.identity.params.team.as_deref(), Some("forge"));
        assert_eq!(request.identity.params.role.as_deref(), Some(role));
        assert_eq!(
            request
                .identity
                .params
                .lane
                .as_ref()
                .and_then(crate::ids::Lane::pin_name)
                .as_ref()
                .map(crate::ids::LaneName::as_str),
            Some("saved-channel")
        );
        assert_eq!(request.identity.params.channel, None);
        assert!(!["planner", "coder"].contains(&request.identity.launch_id.as_deref().unwrap()));
    }
}

#[test]
fn concurrent_session_set_selects_the_newest_overlap_cluster() {
    // `second` overlaps neither `first` nor `third` on its own, but both
    // bracket it, so the three merge transitively into one working set.
    let overlapping = vec![
        local_session("claude", "first", 9, 17),
        local_session("codex", "second", 13, 16),
        local_session("claude", "third", 10, 18),
    ];
    // A day apart: two clusters that never touch.
    let disjoint = vec![
        local_session("claude", "yesterday", 9, 10),
        local_session("codex", "today", 33, 34),
    ];

    for (label, observations, expect_resume, expect_skipped) in [
        (
            "transitive overlap merges, newest first",
            overlapping,
            vec!["third", "first", "second"],
            vec![],
        ),
        (
            "only the newest disjoint run resumes",
            disjoint,
            vec!["today"],
            vec!["yesterday"],
        ),
        ("nothing observed", Vec::new(), vec![], vec![]),
    ] {
        let (resume, skipped) = concurrent_session_set(observations);
        assert_eq!(session_ids(&resume), expect_resume, "{label}");
        assert_eq!(session_ids(&skipped), expect_skipped, "{label}");
    }
}

#[test]
fn discovered_candidate_requires_session_and_workspace() {
    let mut observation = local_session("claude", "only", 9, 10);
    observation.session_id = AgentSessionId::from("");
    assert!(ResumeCandidate::from_observation(&observation, None).is_none());

    observation.session_id = AgentSessionId::from("only");
    observation.workspace = PathBuf::new();
    assert!(ResumeCandidate::from_observation(&observation, None).is_none());
}

/// Lane selectors resolve to a place before anything is planned. A durable
/// agent outranks a same-named worktree, a scope matches a worktree by name,
/// branch, full path, or directory name, and a PR marker outranks the legacy
/// `pr-<n>` naming. Each case reports the resolved worktree through `Removed`.
#[test]
fn lane_selectors_resolve_to_a_place() {
    let durable = in_lane(
        AgentState {
            ..agent("codex", "durable", "/other/agent-lane", 1)
        },
        "docs",
    );
    let agent_lane = [durable];
    let review = [LaneWorktree {
        name: "review".to_owned(),
        path: PathBuf::from("/repo-worktrees/docs"),
        branch: Some("feat/docs".to_owned()),
    }];
    let scope = |name: &str| LaneResumeSelector::Scope(name.to_owned());

    for (label, selector, agents, worktrees, resolved) in [
        (
            "a durable agent outranks a colliding worktree name",
            scope("docs"),
            agent_lane.as_slice(),
            [lane_worktree("docs", "feat/docs")].as_slice(),
            "agent-lane",
        ),
        (
            "scope by worktree name",
            scope("review"),
            &[],
            &review,
            "review",
        ),
        (
            "scope by branch",
            scope("feat/docs"),
            &[],
            &review,
            "review",
        ),
        (
            "scope by directory name",
            scope("docs"),
            &[],
            &review,
            "review",
        ),
    ] {
        let error = LaneCase::new(selector, agents)
            .worktrees(worktrees)
            .path_exists(|_| false)
            .liveness(live)
            .run()
            .unwrap_err();
        assert!(
            matches!(error, LaneResumeError::Removed { ref worktree, .. } if worktree == resolved),
            "{label}: got {error:?}"
        );
    }
}

#[test]
fn lane_focus_uses_freshest_live_member_after_pane_dedupe() {
    let agents = [
        agent_on_pane("codex", "older", "/lane", 20, "shared"),
        agent_on_pane("claude", "other", "/lane", 5, "other"),
        agent_on_pane("codex", "newer", "/lane", 2, "shared"),
    ];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .liveness(live)
        .restore(|| panic!("focus must not load restore config"))
        .run()
        .unwrap();

    assert!(matches!(
        action,
        LaneResumeAction::Focus { kind, launch, .. } if kind == "codex" && launch == "newer"
    ));
}

#[test]
fn lane_focus_accepts_ended_straggler_without_stored_pane_binding() {
    let mut straggler = agent("claude", "straggler", "/lane", 1);
    straggler.ended_at = Some(Timestamp::UNIX_EPOCH);
    straggler.pane = None;
    straggler.runtime_owner = Some(crate::pane::RuntimeOwner::new(
        crate::pane::RuntimeOwnerKind::Agent,
        "straggler",
        77,
        Some("12345".to_owned()),
    ));
    let action = LaneCase::new(
        LaneResumeSelector::Current,
        std::slice::from_ref(&straggler),
    )
    .current_root("/lane")
    .liveness(|_| AgentLiveness::Live { pid: 77 })
    .restore(|| panic!("focus must not load restore config"))
    .run()
    .expect("ended live straggler without stored pane should still reach Focus handling");
    assert!(matches!(
        action,
        LaneResumeAction::Focus { kind, launch, .. }
            if kind == "claude" && launch == "straggler"
    ));

    let mut unended_no_pane = agent("claude", "unended", "/lane", 1);
    unended_no_pane.pane = None;
    let err = LaneCase::new(
        LaneResumeSelector::Current,
        std::slice::from_ref(&unended_no_pane),
    )
    .current_root("/lane")
    .liveness(live)
    .restore(|| panic!("focus must not load restore config"))
    .run()
    .unwrap_err();
    assert_eq!(err, LaneResumeError::LiveNoPane);
}

#[test]
fn lane_partial_resume_targets_live_pane_and_only_seeds_closed_members() {
    let agents = [
        agent_on_pane("claude", "live", "/lane", 1, "live-pane"),
        agent_on_pane("codex", "closed", "/lane", 2, "closed-pane"),
    ];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .liveness(|agent| {
            if agent.agent_id.as_str() == "live" {
                AgentLiveness::Live { pid: 7 }
            } else {
                AgentLiveness::Dead
            }
        })
        .run()
        .unwrap();

    let LaneResumeAction::SplitClosed {
        target_pane_id,
        commands,
        live_labels,
        ..
    } = action
    else {
        panic!("expected partial split");
    };
    assert_eq!(target_pane_id, pane_id("live-pane"));
    assert_eq!(commands.len(), 1);
    assert!(matches!(
        decode_exec_request(&commands[0].argv).action,
        crate::harness::launch::ExecAction::Resume { ref session_id, .. }
            if session_id == "closed"
    ));
    // The CLI prints each label as-is, so it must already carry exactly one `@`.
    let [label] = live_labels.as_slice() else {
        panic!("expected one live label, got {live_labels:?}");
    };
    assert!(
        label.starts_with('@') && !label.starts_with("@@"),
        "{label}"
    );
}

#[test]
fn a_split_pane_pins_the_lanes_pin_name_and_prints_its_routing_name() {
    use crate::ids::{Lane, LaneHome};
    for (home, path, scope, pin) in [
        (LaneHome::Foreign, "/elsewhere/other", "#other", None),
        (
            LaneHome::Worktree,
            "/repo-worktrees/feat",
            "#feat",
            Some("feat"),
        ),
        (LaneHome::Trunk, "/repo", "#root", None),
    ] {
        let agents = [
            agent_on_pane("claude", "live", path, 1, "live-pane"),
            agent_on_pane("codex", "closed", path, 2, "closed-pane"),
        ]
        .map(|mut agent| {
            agent.lane = Some(Lane::own(home, path));
            agent.project_lane();
            agent
        });
        let action = LaneCase::new(LaneResumeSelector::Scope(scope.into()), &agents)
            .liveness(|agent| {
                if agent.agent_id.as_str() == "live" {
                    AgentLiveness::Live { pid: 7 }
                } else {
                    AgentLiveness::Dead
                }
            })
            .run()
            .unwrap();
        let LaneResumeAction::SplitClosed {
            lane_label,
            channel,
            ..
        } = action
        else {
            panic!("{scope}: expected partial split");
        };
        assert_eq!(channel.as_ref().map(LaneName::as_str), pin, "{scope}");
        assert_eq!(lane_label, scope);
    }
}

fn split_team_restore(root: &Path) -> LaneRestoreConfig {
    let (mut teams, mut profiles, commands) = team_configs();
    let team = teams.0.get_mut("forge").unwrap();
    for (role, stage) in team.roles.iter_mut().zip(["Plan", "Code"]) {
        role.owns = vec![stage.into()];
        let prompt = root.join(format!("{}.md", role.role));
        std::fs::write(&prompt, format!("{} instructions", role.role)).unwrap();
        profiles
            .0
            .get_mut(&role.profile)
            .unwrap()
            .system_prompt_file = Some(crate::config::PromptSource::File(prompt));
    }
    team.roles[0].effort = Some("high".into());
    let prompt = root.join("team.md");
    std::fs::write(&prompt, "Team instructions").unwrap();
    team.append_system_prompt_files = vec![crate::config::PromptSource::File(prompt)];
    LaneRestoreConfig::from_test_tables(
        teams,
        profiles,
        commands,
        crate::config::Selection::default(),
    )
}

fn split_member(id: &str, role: &str, secs_ago: i64) -> AgentState {
    let (kind, profile) = if role == "coder" {
        ("codex", "codex-code")
    } else {
        ("claude", "claude-plan")
    };
    in_lane(
        AgentState {
            profile: Some(profile.into()),
            name: Some(id.into()),
            name_explicit: true,
            ..team_agent(kind, id, role, "/lane", secs_ago)
        },
        "lane",
    )
}

fn split_lane<'a>(agents: &'a [AgentState], restore: LaneRestoreConfig) -> LaneCase<'a> {
    LaneCase::new(LaneResumeSelector::Current, agents)
        .current_root("/lane")
        .liveness(|agent| {
            if agent.agent_id.as_str() == "live" {
                live(agent)
            } else {
                dead(agent)
            }
        })
        .restore(|| Ok(restore))
}

#[test]
fn lane_split_keeps_the_fresh_role_and_team_prompt_layers() {
    let root = tempfile::tempdir().unwrap();
    let restore = split_team_restore(root.path());
    let fresh = crate::harness::spec::resolve_team(
        "forge",
        restore.teams(),
        &restore.profiles,
        &restore.commands,
    )
    .unwrap();
    let planner = fresh.agent_cells().next().unwrap();
    assert!(planner.team_prompt.is_some());
    let agents = [
        split_member("live", "coder", 1),
        split_member("closed", "planner", 2),
    ];
    let LaneResumeAction::SplitClosed {
        commands, warnings, ..
    } = split_lane(&agents, restore).run().unwrap()
    else {
        panic!("expected partial split");
    };
    let request = decode_exec_request(&commands[0].argv);
    assert_eq!(request.team_prompt, planner.team_prompt);
    assert_eq!(request.system_prompt_file, planner.system_prompt_file);
    assert_eq!(request.identity.params.effort.as_deref(), Some("high"));
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn single_seat_resume_keeps_role_binding_team_prompt_and_identity() {
    let root = tempfile::tempdir().unwrap();
    let restore = split_team_restore(root.path());
    let fresh = crate::harness::spec::resolve_team(
        "forge",
        restore.teams(),
        &restore.profiles,
        &restore.commands,
    )
    .unwrap();
    let planner = fresh.agent_cells().next().unwrap();
    assert!(planner.team_prompt.is_some());
    let mut member = split_member("closed", "planner", 2);
    member.launch_id = Some("launch-seat-1".into());
    let peers = [split_member("live", "coder", 1), member.clone()];
    let (plan, facts, team) = plan_recorded_seat_resume(
        &member,
        &peers,
        &restore,
        ctx(1, None, &restore.profiles),
        &SingleResumeOptions::default(),
        |_| true,
        |_| true,
    );
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
    assert!(facts.is_some());
    assert!(team.is_some());
    let request = decode_exec_request(&single_pane_argv(&plan));
    assert_eq!(request.team_prompt, planner.team_prompt);
    assert_eq!(request.system_prompt_file, planner.system_prompt_file);
    assert_eq!(request.identity.params.team.as_deref(), Some("forge"));
    assert_eq!(request.identity.params.role.as_deref(), Some("planner"));
    assert_eq!(request.identity.params.effort.as_deref(), Some("high"));
    assert_eq!(request.identity.params.lane, member.lane);
    assert_eq!(request.identity.name.as_deref(), Some("closed"));
    assert_eq!(request.identity.launch_id.as_deref(), Some("launch-seat-1"));
}

#[test]
fn single_seat_resume_honors_launch_overrides_while_keeping_team_prompt() {
    let root = tempfile::tempdir().unwrap();
    let restore = split_team_restore(root.path());
    let fresh = crate::harness::spec::resolve_team(
        "forge",
        restore.teams(),
        &restore.profiles,
        &restore.commands,
    )
    .unwrap();
    let planner = fresh.agent_cells().next().unwrap();
    let member = split_member("closed", "planner", 2);
    let options = SingleResumeOptions {
        overrides: ResumeOverrides {
            permission_mode: Some(PermissionMode::Yolo),
            preset: crate::agents::LaunchPreset {
                model: Some("opus".into()),
                effort: Some("low".into()),
                fast: Some(true),
                ..Default::default()
            },
            selection: crate::config::Selection::default(),
            team: None,
        },
        isolation: Some(crate::config::Isolation::Host),
        ..Default::default()
    };
    let (plan, facts, team) = plan_recorded_seat_resume(
        &member,
        std::slice::from_ref(&member),
        &restore,
        ctx(1, None, &restore.profiles),
        &options,
        |_| true,
        |_| true,
    );
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
    assert!(team.is_some());
    assert_eq!(facts.unwrap().isolation, crate::config::Isolation::Host);
    let request = decode_exec_request(&single_pane_argv(&plan));
    assert_eq!(request.team_prompt, planner.team_prompt);
    assert_eq!(request.identity.params.mode, Some(PermissionMode::Yolo));
    assert_eq!(request.identity.params.model.as_deref(), Some("opus"));
    assert_eq!(request.identity.params.effort.as_deref(), Some("low"));
    assert_eq!(request.identity.params.fast, Some(true));

    let model_only = SingleResumeOptions {
        overrides: ResumeOverrides {
            preset: crate::agents::LaunchPreset {
                model: Some("opus".into()),
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let (model_plan, _, model_team) = plan_recorded_seat_resume(
        &member,
        std::slice::from_ref(&member),
        &restore,
        ctx(1, None, &restore.profiles),
        &model_only,
        |_| true,
        |_| true,
    );
    assert!(model_plan.skipped.is_empty(), "{:?}", model_plan.skipped);
    assert!(model_team.is_some());
    let model_req = decode_exec_request(&single_pane_argv(&model_plan));
    assert_eq!(model_req.team_prompt, planner.team_prompt);
    assert_eq!(model_req.identity.params.model.as_deref(), Some("opus"));
    assert_eq!(model_req.identity.params.effort.as_deref(), Some("high"));
}

#[test]
fn single_seat_resume_degrades_with_warning_when_team_or_role_is_gone() {
    let root = tempfile::tempdir().unwrap();
    let (_, profiles, commands) = team_configs();
    let missing_team = LaneRestoreConfig::from_test_tables(
        TeamsConfig::default(),
        profiles,
        commands,
        crate::config::Selection::default(),
    );
    let member = split_member("closed", "planner", 2);
    let (plan, _, team) = plan_recorded_seat_resume(
        &member,
        std::slice::from_ref(&member),
        &missing_team,
        ctx(1, None, &missing_team.profiles),
        &SingleResumeOptions::default(),
        |_| true,
        |_| true,
    );
    assert!(team.is_none());
    assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
    let request = decode_exec_request(&single_pane_argv(&plan));
    assert_eq!(request.team_prompt, None);
    assert_eq!(request.identity.params.team.as_deref(), Some("forge"));
    assert_eq!(request.identity.params.role.as_deref(), Some("planner"));
    assert!(
        plan.warnings
            .iter()
            .any(|warning| warning.contains("forge") && warning.contains("individual sessions")),
        "{:?}",
        plan.warnings
    );

    let mut missing_role_restore = split_team_restore(root.path());
    missing_role_restore
        .effective
        .teams
        .0
        .get_mut("forge")
        .unwrap()
        .roles
        .retain(|role| role.role != "planner");
    let (role_plan, _, role_team) = plan_recorded_seat_resume(
        &member,
        std::slice::from_ref(&member),
        &missing_role_restore,
        ctx(1, None, &missing_role_restore.profiles),
        &SingleResumeOptions::default(),
        |_| true,
        |_| true,
    );
    assert!(role_team.is_none());
    assert!(role_plan.skipped.is_empty(), "{:?}", role_plan.skipped);
    let role_req = decode_exec_request(&single_pane_argv(&role_plan));
    assert_eq!(role_req.team_prompt, None);
    assert!(
        role_plan
            .warnings
            .iter()
            .any(|warning| warning.contains("forge") && warning.contains("planner")),
        "{:?}",
        role_plan.warnings
    );
}

#[test]
fn lane_split_warns_with_the_missing_teams_definition_cause() {
    let root = tempfile::tempdir().unwrap();
    let agents = [
        split_member("live", "coder", 1),
        split_member("closed", "planner", 2),
    ];
    let failure = "/definitions/teams/forge.md: invalid team";
    let multiple =
        format!("{failure}\n\n/definitions/teams/forge/TEAM.md: duplicate team definition");
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for cause in [None, Some(failure), Some(multiple.as_str())] {
        let mut restore = split_team_restore(root.path());
        restore.clear_teams();
        if let Some(cause) = cause {
            restore
                .failed_definitions
                .insert("forge".into(), cause.into());
        }
        let LaneResumeAction::SplitClosed {
            commands, warnings, ..
        } = split_lane(&agents, restore).run().unwrap()
        else {
            panic!("expected partial split");
        };
        assert_eq!(decode_exec_request(&commands[0].argv).team_prompt, None);
        actual.push(warnings);
        let cause =
            cause.unwrap_or("the config read for recovery has no definition for team `forge`");
        let consequence = "members @planner#lane (@closed) resume as individual sessions \
                           without the team's prompt layers";
        expected.push(vec![if cause.contains('\n') {
            format!("cannot restore team `forge` in #lane: {consequence}\n{cause}")
        } else {
            format!("cannot restore team `forge` in #lane: {cause}; {consequence}")
        }]);
    }
    assert_eq!(actual, expected);
}

#[test]
fn lane_split_warns_when_the_recorded_role_is_no_longer_bound() {
    let root = tempfile::tempdir().unwrap();
    let mut closed = split_member("closed", "planner", 2);
    closed.role = Some("retired".into());
    let agents = [split_member("live", "coder", 1), closed];
    let LaneResumeAction::SplitClosed {
        commands, warnings, ..
    } = split_lane(&agents, split_team_restore(root.path()))
        .run()
        .unwrap()
    else {
        panic!("expected partial split");
    };
    assert_eq!(decode_exec_request(&commands[0].argv).team_prompt, None);
    assert_eq!(
        warnings,
        [
            "cannot restore team `forge` in #lane: team `forge` has no role `retired`; \
         declared roles: planner, coder; members @retired#lane (@closed) resume as individual sessions \
         without the team's prompt layers"
        ]
    );
}

#[test]
fn lane_split_rejected_team_prompt_keeps_the_solo_profile() {
    let root = tempfile::tempdir().unwrap();
    let mut restore = split_team_restore(root.path());
    restore
        .profiles
        .0
        .get_mut("claude-plan")
        .unwrap()
        .system_prompt_file = None;
    let profile = restore.profiles.0.get_mut("claude-plan").unwrap();
    profile.model = Some("sonnet".into());
    let agents = [
        split_member("live", "coder", 1),
        split_member("closed", "planner", 2),
    ];
    let LaneResumeAction::SplitClosed {
        commands, warnings, ..
    } = split_lane(&agents, restore).run().unwrap()
    else {
        panic!("expected partial split");
    };
    let request = decode_exec_request(&commands[0].argv);
    assert_eq!(request.team_prompt, None);
    assert_eq!(request.identity.params.model.as_deref(), Some("sonnet"));
    assert_eq!(
        warnings,
        [format!(
            "cannot restore team `forge` in #lane: team `forge` sets consensus or a team prompt, \
             but role `planner` (claude) has no base system prompt to compose them onto; give \
             role planner's profile a body or `traits:` or pass `--system-prompt-file`, or write \
             {} with a nonempty body as the claude harness base (run `rimz agents validate` if it \
             did not load); members @planner#lane (@closed) resume as individual sessions without \
             the team's prompt layers",
            crate::disk::paths::agents_home()
                .join("agents/claude.md")
                .display()
        )]
    );
}

#[test]
fn check_recorded_seat_config_matches_solo_fallback_when_team_prompt_rejected() {
    let root = tempfile::tempdir().unwrap();
    let mut restore = split_team_restore(root.path());
    let profile = restore.profiles.0.get_mut("claude-plan").unwrap();
    profile.system_prompt_file = None;
    profile.model = Some("sonnet".into());
    let mut effective =
        crate::config::effective::LaunchAgents::from_test_teams(restore.teams().clone());
    effective.profiles = restore.profiles.clone();
    let live = split_member("live", "coder", 1);
    let closed = split_member("closed", "planner", 2);
    let peers = [&live, &closed];
    let config = check_recorded_seat_config(
        &effective,
        &crate::config::Selection::default(),
        Some(&closed),
        &peers,
        &closed.kind,
        closed.profile.as_deref(),
        closed.team.as_deref(),
        closed.role.as_deref(),
        false,
    );
    assert_eq!(
        config,
        RecordedSeatConfig::SoloFallback(SoloFallbackReason::TeamPostureRejected),
        "bound seat rejected only by team prompt must fall back to solo"
    );

    let mut wrong_kind = closed.clone();
    wrong_kind.kind = AgentKind::new_unchecked("codex");
    let kind_changed = check_recorded_seat_config(
        &effective,
        &crate::config::Selection::default(),
        Some(&wrong_kind),
        &[&live, &wrong_kind],
        &wrong_kind.kind,
        wrong_kind.profile.as_deref(),
        wrong_kind.team.as_deref(),
        wrong_kind.role.as_deref(),
        false,
    );
    assert_eq!(
        kind_changed,
        RecordedSeatConfig::ProfileUnresolved,
        "bound seat whose solo profile also degrades must remain unresolved"
    );
}

#[test]
fn lane_split_groups_missing_team_notices_and_excludes_skipped_members() {
    let root = tempfile::tempdir().unwrap();
    let mut restore = split_team_restore(root.path());
    restore.clear_teams();
    let agents = [
        split_member("live", "coder", 1),
        split_member("older", "planner", 4),
        split_member("skipped", "planner", 2),
        split_member("newer", "planner", 3),
    ];
    let LaneResumeAction::SplitClosed {
        commands,
        warnings,
        skipped,
        ..
    } = split_lane(&agents, restore)
        .session_backed(|agent| agent.agent_id.as_str() != "skipped")
        .run()
        .unwrap()
    else {
        panic!("expected partial split");
    };
    assert_eq!(commands.len(), 2);
    for command in commands {
        assert_eq!(decode_exec_request(&command.argv).team_prompt, None);
    }
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].reason, ResumeSkipReason::NoConversation);
    assert_eq!(
        warnings,
        [
            "cannot restore team `forge` in #lane: the config read for recovery has no definition \
         for team `forge`; members @newer#lane, @older#lane resume as individual sessions \
         without the team's prompt layers"
        ]
    );
}

#[test]
fn lane_split_missing_profile_keeps_only_the_existing_solo_warning() {
    let root = tempfile::tempdir().unwrap();
    let mut restore = split_team_restore(root.path());
    restore.profiles.0.remove("claude-plan");
    let reason = posture_for("claude", Some("claude-plan"), None, &restore.profiles)
        .degraded
        .unwrap();
    let agents = [
        split_member("live", "coder", 1),
        split_member("closed", "planner", 2),
    ];
    let LaneResumeAction::SplitClosed {
        commands, warnings, ..
    } = split_lane(&agents, restore).run().unwrap()
    else {
        panic!("expected partial split");
    };
    let request = decode_exec_request(&commands[0].argv);
    assert_eq!(request.team_prompt, None);
    assert_eq!(request.system_prompt_file, None);
    assert_eq!(warnings, [format!("{reason}; resuming bare")]);
}

#[test]
fn lane_split_role_notice_does_not_name_a_restored_teammate() {
    let root = tempfile::tempdir().unwrap();
    let mut retired = split_member("retired", "coder", 2);
    retired.role = Some("retired".into());
    let agents = [
        split_member("live", "coder", 1),
        split_member("closed", "planner", 3),
        retired,
    ];
    let LaneResumeAction::SplitClosed {
        commands, warnings, ..
    } = split_lane(&agents, split_team_restore(root.path()))
        .run()
        .unwrap()
    else {
        panic!("expected partial split");
    };
    let prompts = commands
        .iter()
        .map(|command| decode_exec_request(&command.argv).team_prompt.is_some())
        .collect::<Vec<_>>();
    assert_eq!(
        warnings,
        [
            "cannot restore team `forge` in #lane: team `forge` has no role `retired`; \
         declared roles: planner, coder; members @retired#lane resume as individual sessions \
         without the team's prompt layers"
        ]
    );
    assert_eq!(prompts, [false, true]);
}

#[test]
fn lane_split_notices_follow_solo_warnings_in_first_affected_member_order() {
    let root = tempfile::tempdir().unwrap();
    let restore = split_team_restore(root.path());
    let mut newer = split_member("newer", "planner", 2);
    newer.role = Some("retired".into());
    let mut older = split_member("older", "planner", 3);
    older.team = Some("unavailable".into());
    older.profile = Some("missing".into());
    let reason = posture_for("claude", Some("missing"), None, &restore.profiles)
        .degraded
        .unwrap();
    let agents = [split_member("live", "coder", 1), older, newer];
    let LaneResumeAction::SplitClosed {
        commands, warnings, ..
    } = split_lane(&agents, restore).run().unwrap()
    else {
        panic!("expected partial split");
    };
    for command in commands {
        assert_eq!(decode_exec_request(&command.argv).team_prompt, None);
    }
    assert_eq!(
        warnings,
        [
            format!("{reason}; resuming bare"),
            "cannot restore team `forge` in #lane: team `forge` has no role `retired`; \
         declared roles: planner, coder; members @retired#lane (@newer) resume as individual sessions \
         without the team's prompt layers"
                .into(),
            "cannot restore team `unavailable` in #lane: the config read for recovery has no \
         definition for team `unavailable`; members @planner#lane (@older) resume as individual \
         sessions without the team's prompt layers"
                .into(),
        ]
    );
}

#[test]
fn lane_split_notices_exclude_members_skipped_for_unsupported_prompts() {
    let root = tempfile::tempdir().unwrap();
    let mut restore = split_team_restore(root.path());
    restore.clear_teams();
    let mut unsupported = profile("claude");
    unsupported.append_system_prompt_files = vec![crate::config::PromptSource::Text {
        origin: "/solo.md".into(),
        text: "Solo instructions without a base".into(),
    }];
    restore.profiles.0.insert("unsupported".into(), unsupported);
    let mut skipped = split_member("skipped", "planner", 2);
    skipped.profile = Some("unsupported".into());
    let reason = posture_for("claude", Some("unsupported"), None, &restore.profiles)
        .degraded
        .unwrap();
    let agents = [
        split_member("live", "coder", 1),
        skipped,
        split_member("closed", "planner", 3),
    ];
    let LaneResumeAction::SplitClosed {
        commands,
        warnings,
        skipped,
        ..
    } = split_lane(&agents, restore).run().unwrap()
    else {
        panic!("expected partial split");
    };
    assert_eq!(commands.len(), 1);
    assert_eq!(decode_exec_request(&commands[0].argv).team_prompt, None);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].reason, ResumeSkipReason::PromptUnsupported);
    assert_eq!(
        warnings,
        [
            format!("{reason}; not resuming"),
            "cannot restore team `forge` in #lane: the config read for recovery has no definition \
         for team `forge`; members @closed#lane resume as individual sessions \
         without the team's prompt layers"
                .into(),
        ]
    );
}

#[test]
fn lane_rejects_provisional_or_unbacked_conversations() {
    let provisional = [AgentState {
        lane: Some(checkout_lane("/lane")),
        ..agent("codex", "launch_pending", "/lane", 1)
    }];
    let provisional_error = LaneCase::new(LaneResumeSelector::Current, &provisional)
        .current_root("/lane")
        .run()
        .unwrap_err();
    assert_eq!(
        provisional_error,
        LaneResumeError::Nothing {
            scope: "#lane".to_owned()
        }
    );

    let durable = [AgentState {
        lane: Some(checkout_lane("/lane")),
        ..agent("codex", "durable", "/lane", 1)
    }];
    let no_conversation = LaneCase::new(LaneResumeSelector::Current, &durable)
        .current_root("/lane")
        .session_backed(|_| false)
        .run()
        .unwrap_err();
    assert_eq!(
        no_conversation,
        LaneResumeError::Nothing {
            scope: "#lane".to_owned()
        }
    );
}

#[test]
fn lane_listing_groups_deduped_members_and_sorts_freshest_first() {
    let agents = [
        agent_on_pane("codex", "old", "/docs", 30, "docs"),
        agent_on_pane("codex", "new", "/docs", 10, "docs"),
        agent_on_pane("claude", "api", "/api", 2, "api"),
    ]
    .map(|mut agent| {
        crate::testkit::set_own_lane(&mut agent);
        agent
    });
    let action = LaneCase::new(LaneResumeSelector::List, &agents)
        .liveness(|agent| {
            if agent.agent_id.as_str() == "api" {
                AgentLiveness::Live { pid: 7 }
            } else {
                AgentLiveness::Dead
            }
        })
        .restore(|| panic!("listing must not load restore config"))
        .run()
        .unwrap();

    let LaneResumeAction::List { lanes } = action else {
        panic!("expected listing");
    };
    assert_eq!(lanes.len(), 2);
    assert_eq!(lanes[0].label, "#api");
    assert_eq!(lanes[0].live, 1);
    assert_eq!(lanes[1].members, 1);
}

/// A swap leaves the agent's earlier session as an ended row of the same
/// launch; the lane counts and restores its holder alone.
#[test]
fn lane_resume_offers_only_a_swapped_agents_holder() {
    let mut agents = [
        agent_on_pane("claude", "earlier", "/docs", 30, "docs-earlier"),
        agent_on_pane("claude", "holder", "/docs", 10, "docs-holder"),
    ];
    for (epoch, agent) in agents.iter_mut().enumerate() {
        agent.launch_id = Some("launch_a".into());
        agent.epoch = u32::try_from(epoch).unwrap();
        crate::testkit::set_own_lane(agent);
    }
    let action = LaneCase::new(LaneResumeSelector::List, &agents)
        .restore(|| panic!("listing must not load restore config"))
        .run()
        .unwrap();
    let LaneResumeAction::List { lanes } = action else {
        panic!("expected listing");
    };
    assert_eq!(
        lanes.iter().map(|lane| lane.members).collect::<Vec<_>>(),
        [1]
    );
}

#[test]
fn lane_listing_discovers_only_worktrees_without_durable_members() {
    let durable = [agent("codex", "docs", "/repo-worktrees/docs", 5)].map(|mut agent| {
        crate::testkit::set_own_lane(&mut agent);
        agent
    });
    let worktrees = [
        lane_worktree("docs", "feat/docs"),
        lane_worktree("native", "feat/native"),
    ];
    let action = LaneCase::new(LaneResumeSelector::List, &durable)
        .worktrees(&worktrees)
        .discover(|path| {
            assert_eq!(path, Path::new("/repo-worktrees/native"));
            vec![local_session("claude", "native", 9, 10)]
        })
        .restore(|| panic!("listing must not load restore config"))
        .run()
        .unwrap();

    let LaneResumeAction::List { lanes } = action else {
        panic!("expected listing");
    };
    assert_eq!(lanes.len(), 2);
    assert!(lanes.iter().any(|lane| lane.label == "#native"));
}

/// The team tab is planned first and its panes count against the cap, so a
/// flat member only rides along when the cap leaves room for it.
#[test]
fn lane_all_closed_restores_team_first_within_the_cap() {
    for (label, max, entries, panes, over_cap) in [
        (
            "the two team panes consume a cap of two",
            2,
            ["team"].as_slice(),
            [2].as_slice(),
            true,
        ),
        (
            "a cap of three leaves room for the flat member",
            3,
            ["team", "flat"].as_slice(),
            [2, 1].as_slice(),
            false,
        ),
    ] {
        let (teams, profiles, commands) = team_configs();
        let agents = [
            team_agent("claude", "planner", "planner", "/lane", 1),
            team_agent("codex", "coder", "coder", "/lane", 2),
            agent("codex", "flat", "/lane", 3),
        ];
        let action = LaneCase::new(LaneResumeSelector::Current, &agents)
            .current_root("/lane")
            .max(max)
            .restore(|| {
                Ok(LaneRestoreConfig::from_test_tables(
                    teams,
                    profiles,
                    commands,
                    crate::config::Selection::default(),
                ))
            })
            .run()
            .unwrap();

        let LaneResumeAction::RestoreClosed { plan, .. } = action else {
            panic!("expected closed restore: {label}");
        };
        let kinds = plan
            .recovery
            .entries
            .iter()
            .map(|entry| match entry {
                RecoveryEntry::Team(_) => "team",
                RecoveryEntry::Flat(_) => "flat",
            })
            .collect::<Vec<_>>();
        let pane_counts = plan
            .recovery
            .entries
            .iter()
            .map(RecoveryEntry::pane_count)
            .collect::<Vec<_>>();
        assert_eq!(kinds, entries, "{label}");
        assert_eq!(pane_counts, panes, "{label}");
        assert_eq!(
            plan.recovery
                .skipped
                .iter()
                .any(|skip| skip.label == "codex:lane" && skip.reason == ResumeSkipReason::OverCap),
            over_cap,
            "{label}"
        );
    }
}

#[test]
fn lane_restore_gives_a_team_and_a_standalone_agent_in_one_channel_distinct_tabs() {
    let (teams, profiles, commands) = team_configs();
    let in_auth = |agent: AgentState| in_lane(AgentState { ..agent }, "auth");
    let agents = [
        in_auth(team_agent("claude", "planner", "planner", "/lane", 1)),
        in_auth(team_agent("codex", "coder", "coder", "/lane", 2)),
        in_auth(agent("claude", "flat-a", "/lane", 3)),
        in_auth(agent("codex", "flat-b", "/lane", 4)),
    ];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .max(128)
        .restore(|| {
            Ok(LaneRestoreConfig::from_test_tables(
                teams,
                profiles,
                commands,
                crate::config::Selection::default(),
            ))
        })
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected closed restore");
    };

    let entry_labels: Vec<&str> = plan
        .recovery
        .entries
        .iter()
        .map(RecoveryEntry::label)
        .collect();
    assert_eq!(
        entry_labels,
        ["#auth", "#auth-2", "#auth-2"],
        "team keeps #auth and colliding flat tabs share the next free label"
    );
    assert_eq!(
        plan.recovery.labels(),
        ["#auth", "#auth-2"],
        "user-facing label lists name each distinct label once"
    );
}

#[test]
fn recovery_plan_gives_colliding_teams_unique_labels_and_relabels_flat_past_them() {
    let (_, profiles, commands) = team_configs();
    let teams: TeamsConfig = toml::from_str(
        r#"
        [alpha]
        leader = "planner"
        layout = "planner,coder"
        roles = [
            { role = "planner", profile = "claude-plan" },
            { role = "coder", profile = "codex-code" },
        ]
        [beta]
        leader = "planner"
        layout = "planner,coder"
        roles = [
            { role = "planner", profile = "claude-plan" },
            { role = "coder", profile = "codex-code" },
        ]
        [gamma]
        leader = "planner"
        layout = "planner,coder"
        roles = [
            { role = "planner", profile = "claude-plan" },
            { role = "coder", profile = "codex-code" },
        ]
        "#,
    )
    .expect("multi-team fixture");
    let named_team = |team: &str, id: &str, role: &str, lane: &str, secs_ago: i64| {
        in_lane(
            AgentState {
                team: Some(team.to_owned()),
                role: Some(role.to_owned()),
                ..agent(
                    if role == "planner" { "claude" } else { "codex" },
                    id,
                    "/lane",
                    secs_ago,
                )
            },
            lane,
        )
    };
    let agents = [
        named_team("alpha", "a-plan", "planner", "auth", 1),
        named_team("alpha", "a-code", "coder", "auth", 2),
        named_team("beta", "b-plan", "planner", "auth", 3),
        named_team("beta", "b-code", "coder", "auth", 4),
        named_team("gamma", "g-plan", "planner", "auth-2", 5),
        named_team("gamma", "g-code", "coder", "auth-2", 6),
        in_lane(agent("claude", "flat-a", "/lane", 7), "auth"),
        in_lane(agent("codex", "flat-b", "/lane", 8), "auth"),
    ];
    let (team_plan, flat_agents) = split_team_and_flat(
        &agents,
        &AccountsConfig::default(),
        &crate::config::effective::LaunchAgents::from_test_teams(teams.clone()),
        &profiles,
        &commands,
        &crate::config::Selection::default(),
        None,
        &WORKSPACE,
        |_| true,
        |_| true,
        false,
        &agents,
        dead,
        |_| None,
    );
    let flat = plan_resume_detailed(
        &flat_agents,
        &BTreeSet::new(),
        ctx(128, None, &profiles),
        |_| true,
        |_| true,
        |_| None,
    );
    let recovery = RecoveryPlan::new(team_plan, flat);
    let labeled: Vec<(&str, &str)> = recovery
        .entries
        .iter()
        .map(|entry| match entry {
            RecoveryEntry::Team(team) => (team.team.as_str(), team.label.as_str()),
            RecoveryEntry::Flat(flat) => ("flat", flat.tab.label.as_str()),
        })
        .collect();
    assert_eq!(
        labeled,
        [
            ("alpha", "#auth"),
            ("beta", "#auth-3"),
            ("gamma", "#auth-2"),
            ("flat", "#auth-4"),
            ("flat", "#auth-4"),
        ],
        "colliding teams skip names already held by other teams, and colliding flat tabs skip every team label"
    );
}

#[test]
fn closed_lane_restore_orders_team_and_flat_tabs_by_freshness() {
    let (teams, profiles, commands) = team_configs();
    let in_auth = |agent: AgentState| in_lane(AgentState { ..agent }, "auth");
    let agents = [
        in_auth(agent("claude", "newest-flat", "/lane", 1)),
        in_auth(team_agent("claude", "planner", "planner", "/lane", 10)),
        in_auth(team_agent("codex", "coder", "coder", "/lane", 12)),
        in_auth(agent("codex", "oldest-flat", "/lane", 20)),
    ];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .max(128)
        .restore(|| {
            Ok(LaneRestoreConfig::from_test_tables(
                teams,
                profiles,
                commands,
                crate::config::Selection::default(),
            ))
        })
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected closed restore");
    };
    let order: Vec<(&str, &str)> = plan
        .recovery
        .entries
        .iter()
        .map(|entry| match entry {
            RecoveryEntry::Team(team) => ("team", team.label.as_str()),
            RecoveryEntry::Flat(flat) => (flat.pane_keys[0].1.as_str(), flat.tab.label.as_str()),
        })
        .collect();
    assert_eq!(
        order,
        [
            ("newest-flat", "#auth-2"),
            ("team", "#auth"),
            ("oldest-flat", "#auth-2"),
        ],
        "closed lane restore must order team and flat tabs freshest first"
    );
}

#[test]
fn lane_all_closed_drops_launched_children_of_team_and_flat_roots() {
    let (teams, profiles, commands) = team_configs();
    let agents = [
        team_agent("claude", "planner", "planner", "/lane", 1),
        team_agent("codex", "coder", "coder", "/lane", 2),
        agent("claude", "flat", "/lane", 3),
        child_agent("opencode", "planner-child", "planner", "/lane", 4),
        child_agent("opencode", "flat-child", "flat", "/lane", 5),
    ];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .max(128)
        .restore(|| {
            Ok(LaneRestoreConfig::from_test_tables(
                teams,
                profiles,
                commands,
                crate::config::Selection::default(),
            ))
        })
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected closed restore");
    };
    let entries = plan
        .recovery
        .entries
        .iter()
        .map(|entry| match entry {
            RecoveryEntry::Team(_) => "team",
            RecoveryEntry::Flat(_) => "flat",
        })
        .collect::<Vec<_>>();
    assert_eq!(entries, ["team", "flat"]);
    assert_eq!(
        plan.recovery
            .entries
            .iter()
            .map(RecoveryEntry::pane_count)
            .collect::<Vec<_>>(),
        [2, 1],
        "launched children must not add flat panes"
    );
    for entry in &plan.recovery.entries {
        match entry {
            RecoveryEntry::Team(team) => assert_eq!(
                team.cohort.seeds.iter().map(resume_id).collect::<Vec<_>>(),
                [Some("planner"), Some("coder")]
            ),
            RecoveryEntry::Flat(flat) => {
                for argv in single_column(&flat.tab) {
                    assert!(
                        matches!(
                            decode_exec_request(&argv).action,
                            crate::harness::launch::ExecAction::Resume { ref session_id, .. }
                                if session_id == "flat"
                        ),
                        "only the flat root session may resume, not either child"
                    );
                }
            }
        }
    }
    assert_eq!(
        plan.preflight_kinds
            .iter()
            .map(AgentKind::as_str)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["claude", "codex"]),
        "child providers must not enter preflight"
    );
    assert!(
        plan.recovery.skipped.is_empty(),
        "children are dropped, not skipped"
    );
}

#[test]
fn lane_partial_resume_drops_closed_launched_child() {
    let agents = [
        agent("claude", "live", "/lane", 1),
        agent("codex", "closed", "/lane", 2),
        child_agent("opencode", "child", "live", "/lane", 3),
    ];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .liveness(|agent| {
            if agent.agent_id.as_str() == "live" {
                live(agent)
            } else {
                dead(agent)
            }
        })
        .run()
        .unwrap();
    let LaneResumeAction::SplitClosed {
        commands,
        live_labels,
        preflight_kinds,
        ..
    } = action
    else {
        panic!("expected partial split");
    };
    assert_eq!(
        commands.len(),
        1,
        "closed child must not receive a resume command"
    );
    assert!(matches!(
        decode_exec_request(&commands[0].argv).action,
        crate::harness::launch::ExecAction::Resume { ref session_id, .. }
            if session_id == "closed"
    ));
    assert_eq!(preflight_kinds, [AgentKind::new_unchecked("codex")]);
    assert_eq!(live_labels.len(), 1);
}

#[test]
fn lane_live_child_does_not_make_closed_root_live() {
    let agents = [
        agent("claude", "root", "/lane", 2),
        child_agent("codex", "child", "root", "/lane", 1),
    ];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .liveness(|agent| {
            if agent.agent_id.as_str() == "child" {
                live(agent)
            } else {
                dead(agent)
            }
        })
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("live child must not make the lane live: {action:?}");
    };
    let [RecoveryEntry::Flat(flat)] = plan.recovery.entries.as_slice() else {
        panic!("expected one flat root tab");
    };
    assert_eq!(flat.pane_count(), 1);
    assert!(matches!(
        decode_exec_request(&first_argv(&flat.tab)).action,
        crate::harness::launch::ExecAction::Resume { ref session_id, .. }
            if session_id == "root"
    ));
}

#[test]
fn lane_listing_excludes_closed_and_live_launched_children() {
    let agents = [
        agent("claude", "closed-root", "/closed", 10),
        child_agent("codex", "closed-child-one", "closed-root", "/closed", 11),
        child_agent("codex", "closed-child-two", "closed-root", "/closed", 12),
        agent("claude", "live-root", "/live", 1),
        child_agent("codex", "live-child", "live-root", "/live", 2),
    ]
    .map(|mut agent| {
        crate::testkit::set_own_lane(&mut agent);
        agent
    });
    let action = LaneCase::new(LaneResumeSelector::List, &agents)
        .liveness(|agent| {
            if agent.worktree_path.as_deref() == Some("/live") {
                live(agent)
            } else {
                dead(agent)
            }
        })
        .restore(|| panic!("listing must not load restore config"))
        .run()
        .unwrap();
    let LaneResumeAction::List { lanes } = action else {
        panic!("expected listing");
    };
    assert_eq!(
        lanes
            .iter()
            .map(|lane| (lane.label.as_str(), lane.members, lane.live))
            .collect::<Vec<_>>(),
        [("#live", 1, 1), ("#closed", 1, 0)],
        "MEMBERS and LIVE must exclude closed-child-one, closed-child-two, and live-child"
    );
}

#[test]
fn lane_recovery_materializes_team_first_and_fails_strictly() {
    let dir = tempfile::tempdir().expect("test root");
    let lane = dir.path().join("lane");
    std::fs::create_dir(&lane).expect("lane");
    let Ok(init) = std::process::Command::new("git")
        .arg("-C")
        .arg(&lane)
        .args(["init", "-q", "-b", "main"])
        .status()
    else {
        return;
    };
    if !init.success() {
        return;
    }
    let lane = lane.to_string_lossy().into_owned();

    let (mut teams, profiles, commands) = team_configs();
    teams.0.get_mut("forge").expect("forge team").stages = vec!["Plan".to_owned()];
    let agents = [
        team_agent("claude", "planner", "planner", &lane, 1),
        team_agent("codex", "coder", "coder", &lane, 2),
        agent("codex", "flat", &lane, 3),
    ];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root(&lane)
        .max(3)
        .restore(|| {
            Ok(LaneRestoreConfig::from_test_tables(
                teams,
                profiles,
                commands,
                crate::config::Selection::default(),
            ))
        })
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected closed restore");
    };
    let workspace = crate::ids::WorkspaceId::from_project_root(dir.path());
    let paths = crate::disk::paths::StatePaths::under(workspace.clone(), &dir.path().join("state"))
        .expect("state paths");
    let runtime = crate::disk::paths::RuntimePaths::under(workspace, &dir.path().join("runtime"))
        .expect("runtime paths");
    let store = Store::open(paths, runtime).expect("store");

    let materialized = plan
        .clone()
        .materialize(&store, "rimz-test")
        .expect("strict lane materialization")
        .resume;
    assert!(materialized.team_launches.is_empty());
    let tabs = materialized.tabs;
    assert_eq!(tabs.len(), 2);
    assert_eq!(tabs[0].pane_count(), 2);
    assert_eq!(tabs[1].pane_count(), 1);
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(&lane)
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .output()
        .expect("git status");
    assert!(status.status.success());
    assert_eq!(status.stdout, b"");

    let mut broken = plan;
    let team = broken
        .recovery
        .entries
        .iter_mut()
        .find_map(|entry| match entry {
            RecoveryEntry::Team(team) => Some(team),
            RecoveryEntry::Flat(_) => None,
        })
        .expect("team entry");
    team.cohort.seeds.fill(CohortSeed::Fresh);
    let healthy = RecoveryEntry::Team(team.clone());
    let crate::harness::spec::Cell::Agent(cell) = &mut team.layout.columns[0].rows[0] else {
        panic!("expected team agent");
    };
    cell.system_prompt_file = Some(dir.path().join("missing-prompt.md").into());
    broken.recovery.entries.insert(0, healthy);
    assert!(broken.materialize(&store, "rimz-test").is_err());
    let events = crate::store::event_log::read_all(&store.paths().events_log).unwrap();
    let failed = events
        .iter()
        .filter(|event| {
            matches!(event.kind(), crate::store::event::EventKind::AgentLaunch(payload)
            if payload.state == crate::store::event::AgentLaunchState::Failed)
        })
        .count();
    assert_eq!(
        failed, 4,
        "a failing team tab must close its own fresh seats and those of the team tab materialized before it"
    );
}

#[test]
fn recovery_plan_sorts_equal_freshness_by_label() {
    let when: Timestamp = "2025-01-01T00:00:00Z".parse().unwrap();
    let zed = AgentState {
        last_activity: when,
        lane: Some(checkout_lane("/work/zed")),
        ..agent("codex", "zed", "/work/zed", 1)
    };
    let alpha = AgentState {
        last_activity: when,
        lane: Some(checkout_lane("/work/alpha")),
        ..agent("codex", "alpha", "/work/alpha", 1)
    };
    let flat = plan_resume_detailed(
        &[zed, alpha],
        &BTreeSet::new(),
        ctx(2, None, &no_profiles()),
        |_| true,
        |_| true,
        |_| None,
    );
    let mut recovery = RecoveryPlan::new(TeamRestorePlan::default(), flat);
    recovery.sort_by_freshness();

    assert_eq!(recovery.labels(), ["#alpha", "#zed"]);
}

#[test]
fn lane_keeps_a_closed_members_standalone_account_and_refuses_an_undeclared_one() {
    let agents = [AgentState {
        name: Some("x".to_owned()),
        login: Some("personal".parse().expect("login name")),
        ..agent("claude", "closed", "/lane", 1)
    }];
    let standalone = claude_accounts("standalone");

    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .accounts(&standalone)
        .run()
        .expect("a closed member resumes on its own standalone account");

    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected closed lane restore");
    };
    let RecoveryEntry::Flat(tab) = &plan.recovery.entries[0] else {
        panic!("expected flat tab");
    };
    let request = decode_exec_request(&first_argv(&tab.tab));
    assert_eq!(
        request.identity.params.login,
        Some("personal".parse().expect("login name"))
    );

    let undeclared = [AgentState {
        name: Some("x".to_owned()),
        login: Some("removed".parse().expect("login name")),
        ..agent("claude", "closed", "/lane", 1)
    }];
    let error = LaneCase::new(LaneResumeSelector::Current, &undeclared)
        .current_root("/lane")
        .accounts(&standalone)
        .run()
        .unwrap_err();
    let text = error.to_string();
    assert!(
        text.contains("removed")
            && text.contains("rimz accounts add claude removed")
            && !text.contains("--account")
            && !text.contains("accounts use"),
        "{text}"
    );
}

#[test]
fn lane_split_keeps_a_shared_pool_members_own_account() {
    let agents = [
        AgentState {
            login: Some("personal".parse().expect("login name")),
            ..agent("claude", "closed", "/lane", 1)
        },
        AgentState {
            pane: Some(PaneRef::from_id(pane_id("live-pane"))),
            ..agent("claude", "live", "/lane", 2)
        },
    ];
    let shared = claude_accounts("shared");

    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .accounts(&shared)
        .liveness(|agent| {
            if agent.agent_id.as_str() == "live" {
                AgentLiveness::Live { pid: 7 }
            } else {
                AgentLiveness::Dead
            }
        })
        .run()
        .unwrap();

    let LaneResumeAction::SplitClosed { commands, .. } = action else {
        panic!("expected partial split");
    };
    let request = decode_exec_request(&commands[0].argv);
    assert!(matches!(
        request.action,
        crate::harness::launch::ExecAction::Resume { ref session_id, .. } if session_id == "closed"
    ));
    assert_eq!(
        request.identity.params.login,
        Some("personal".parse().expect("login name"))
    );
}

#[test]
fn lane_scope_check_agrees_with_resume_and_names_known_lanes() {
    let agents = [
        AgentState {
            lane: Some(checkout_lane("/api")),
            ..agent_on_pane("claude", "api", "/api", 2, "api")
        },
        in_lane(agent("codex", "docs", "/docs", 30), "docs"),
    ];
    let worktrees = [
        lane_worktree("review", "feat/review"),
        LaneWorktree {
            name: "docs".to_owned(),
            path: PathBuf::from("/docs"),
            branch: None,
        },
    ];
    for scope in ["#api", "docs", "#review", "feat/review"] {
        assert_eq!(
            check_lane_scope(scope, &agents, &worktrees),
            Ok(()),
            "{scope}"
        );
        assert!(
            !matches!(
                LaneCase::new(LaneResumeSelector::Scope(scope.to_owned()), &agents)
                    .worktrees(&worktrees)
                    .path_exists(|_| false)
                    .run(),
                Err(LaneResumeError::Unknown { .. })
            ),
            "resume must know `{scope}` too"
        );
    }
    // A path is a second name for a lane, so a managed worktree's path selects none.
    assert!(check_lane_scope("/docs", &agents, &worktrees).is_err());
    assert!(matches!(
        LaneCase::new(LaneResumeSelector::Scope("/docs".to_owned()), &agents)
            .worktrees(&worktrees)
            .run(),
        Err(LaneResumeError::Unknown { .. })
    ));
    assert_eq!(
        check_lane_scope("#nope", &agents, &worktrees),
        Err(vec![
            "#api".to_owned(),
            "#docs".to_owned(),
            "#review".to_owned()
        ])
    );
}

#[test]
fn agents_needing_preflight_excludes_other_lanes_and_discovered_collisions() {
    let other_lane = agent("claude", "shared-id", "/other", 1);
    let this_lane = agent("claude", "local-id", "/lane", 2);
    let agents = [other_lane.clone(), this_lane];

    // Recorded lane restore returns only the restored row in this lane.
    let recorded = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root("/lane")
        .run()
        .expect("recorded lane restore");
    let preflight = recorded.agents_needing_preflight(&agents);
    assert_eq!(
        preflight
            .iter()
            .map(|agent| agent.agent_id.as_str())
            .collect::<Vec<_>>(),
        vec!["local-id"]
    );

    // Discovered lane restore returns no recorded rows even if another lane holds the same id.
    let worktrees = [lane_worktree("docs", "docs")];
    let discovered = LaneCase::new(
        LaneResumeSelector::Scope("docs".into()),
        std::slice::from_ref(&other_lane),
    )
    .worktrees(&worktrees)
    .discover(|_| vec![local_session("claude", "shared-id", 1, 2)])
    .run()
    .expect("discovered lane restore");
    assert!(
        discovered
            .agents_needing_preflight(std::slice::from_ref(&other_lane))
            .is_empty(),
        "discovered lane preflight uses discovered_logins, not another lane's recorded row"
    );
}

#[test]
fn lane_restore_routes_recordless_session_on_its_own_account_availability() {
    use crate::agents::TierSkipReason;

    let tiers: crate::config::tiers::TierConfig =
        toml::from_str("junior = []\nsenior = ['opus', 'sonnet']\n").unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("agents")).unwrap();
    std::fs::write(
        dir.path().join("agents/claude.md"),
        "---\ndescription: Base.\n---\nBase.",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("agents/routed.md"),
        "---\ndescription: Routed.\nharness: claude\ntier: senior\ntools: [Read]\n---\nRoute.",
    )
    .unwrap();
    let loaded = crate::config::definitions::load(
        dir.path(),
        crate::config::definitions::SkillCheck::Skip,
        &crate::config::CommandsConfig::default(),
        &dir.path().join("config.toml"),
        &tiers,
        None,
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let profiles = loaded.agent_profiles;
    let personal: LoginName = "personal".parse().unwrap();
    let accounts: AccountsConfig =
        toml::from_str("[claude.personal]\nhome = '/srv/claude-personal'\n").unwrap();
    let mut member = agent("claude", "sess-1", "/lane", 1);
    member.profile = Some("routed".into());
    member.login = Some(personal.clone());
    let personal_for_closure = personal.clone();
    let selection =
        crate::config::Selection::new(&tiers).availability_by_login(move |kind, login, model| {
            (kind == "claude" && login == Some(&personal_for_closure) && model == "opus")
                .then_some(TierSkipReason::Exhausted { until: None })
        });
    let action = LaneCase::new(LaneResumeSelector::Current, std::slice::from_ref(&member))
        .current_root("/lane")
        .accounts(&accounts)
        .restore(|| {
            Ok(LaneRestoreConfig::from_test_tables(
                TeamsConfig::default(),
                profiles.clone(),
                CommandsConfig::default(),
                selection.clone(),
            ))
        })
        .run()
        .expect("lane restore should succeed");
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected RestoreClosed, got {action:?}");
    };
    let RecoveryEntry::Flat(tab) = &plan.recovery.entries[0] else {
        panic!("expected Flat recovery entry");
    };
    let req = decode_exec_request(&tab.tab.layout.columns[0].panes[0].argv);
    assert_eq!(
        req.identity.params.model.as_deref(),
        Some("sonnet"),
        "record-less session must route on its stamped account's availability, not the room's"
    );
}

#[test]
fn discovered_lane_refuses_undeclared_recorded_root_and_skips_other_account_root() {
    // Undeclared recorded root whose account home was deleted (`session_backed = false`),
    // while its conversation survives in the shared history discovered under the room's login.
    let mut undeclared = agent("claude", "sess-shared", "/lane", 1);
    undeclared.name = Some("scout".into());
    undeclared.login = Some("removed".parse().unwrap());
    let err = LaneCase::new(
        LaneResumeSelector::Current,
        std::slice::from_ref(&undeclared),
    )
    .current_root("/lane")
    .session_backed(|_| false)
    .discover(|_| vec![local_session("claude", "sess-shared", 1, 2)])
    .run()
    .expect_err("discovery must never adopt an undeclared recorded root on the room's account");
    let LaneResumeError::AccountUnavailable(err) = err else {
        panic!("expected AccountUnavailable, got {err:?}");
    };
    let text = err.to_string();
    assert!(
        text.contains("removed") && text.contains("rimz accounts add claude removed"),
        "{text}"
    );

    // Declared recorded root on `personal` whose transcript path is missing (`session_backed =
    // false`), discovered under the room's `default` login: skipped rather than launched on
    // `default`.
    let accounts: AccountsConfig =
        toml::from_str("[claude.personal]\nhome = '/srv/claude-personal'\n").unwrap();
    let mut other = agent("claude", "sess-other", "/lane", 1);
    other.login = Some("personal".parse().unwrap());
    let err = LaneCase::new(LaneResumeSelector::Current, std::slice::from_ref(&other))
        .current_root("/lane")
        .accounts(&accounts)
        .session_backed(|_| false)
        .discover(|_| vec![local_session("claude", "sess-other", 1, 2)])
        .run()
        .expect_err("discovery must never launch a recorded root on another account");
    assert!(
        matches!(err, LaneResumeError::Nothing { .. }),
        "expected Nothing when only the other-account root was discovered, got {err:?}"
    );
}

#[test]
fn recovery_and_resume_label_lists_dedupe_in_plan_order() {
    let mut c1 = agent("claude", "c1", "/repo", 1);
    c1.profile = Some("coder".to_owned());
    set_trunk(&mut c1);
    let mut auth1 = agent("claude", "a1", "/repo-wt/auth", 2);
    auth1.lane = Some(checkout_lane("/repo-wt/auth"));
    let mut c2 = agent("claude", "c2", "/repo", 3);
    c2.profile = Some("coder".to_owned());
    set_trunk(&mut c2);
    let mut bare = agent("claude", "b1", "/repo", 4);
    set_trunk(&mut bare);
    let mut auth2 = agent("codex", "a2", "/repo-wt/auth", 5);
    auth2.lane = Some(checkout_lane("/repo-wt/auth"));

    let profiles = profiles("coder", profile("claude"));
    let flat = plan_resume_detailed(
        &[c1, auth1, c2, bare, auth2],
        &BTreeSet::new(),
        ctx(10, Some(Path::new("/repo")), &profiles),
        |_| true,
        |_| true,
        |_| None,
    );
    let recovery = RecoveryPlan::new(TeamRestorePlan::default(), flat);
    let entry_labels: Vec<&str> = recovery.entries.iter().map(RecoveryEntry::label).collect();
    assert_eq!(entry_labels, ["coder", "#auth", "coder", "claude", "#auth"]);
    assert_eq!(recovery.labels(), ["coder", "#auth", "claude"]);

    let materialized = recovery
        .materialize(
            "rimz-test",
            RecoveryMaterializer::BestEffort {
                store: None,
                workspace_id: &WORKSPACE,
                hibernate_hold: None,
            },
        )
        .expect("materialize flat tabs");
    assert_eq!(materialized.resume.tabs.len(), 5);
    assert_eq!(materialized.resume.labels(), ["coder", "#auth", "claude"]);
}

#[test]
fn lane_resume_keeps_home_team_seat_on_machine_team_when_repo_shadows_name() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::create_dir_all(home.path().join("teams")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/teams")).unwrap();
    std::fs::write(
        home.path().join("agents/reviewer.md"),
        "---\ndescription: Home reviewer\nharness: claude\n---\nHome reviewer.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("teams/crew.md"),
        "---\ndescription: Home crew\nleader: lead\nstages: [HomeStage]\nroles:\n  - role: lead\n    profile: reviewer\n    mode: ask\n    owns: [HomeStage]\n  - role: helper\n    profile: reviewer\n---\nHome crew body.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/reviewer.md"),
        "---\ndescription: Repo reviewer\nharness: claude\n---\nRepo reviewer.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/teams/crew.md"),
        "---\ndescription: Repo crew\nleader: lead\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: reviewer\n    mode: yolo\n    owns: [RepoStage]\n  - role: helper\n    profile: reviewer\n---\nRepo crew body.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    assert!(
        machine.notices.definition_errors.is_empty(),
        "{:?}",
        machine.notices.definition_errors
    );
    let restore_cfg =
        LaneRestoreConfig::load_with_roots(&machine, project.path(), home.path(), |_, _, _| None)
            .expect("lane restore config");

    let cwd = project.path().to_string_lossy().into_owned();
    let mut home_lead = agent("claude", "home-lead", &cwd, 1);
    home_lead.profile = Some("crew.lead".into());
    home_lead.team = Some("crew".into());
    home_lead.role = Some("lead".into());
    home_lead.lane = Some(checkout_lane(&cwd));
    home_lead.mode = None;
    home_lead.record = Some(Box::default());

    let mut repo_lead = agent("claude", "repo-lead", &cwd, 2);
    repo_lead.profile = Some("~crew.lead".into());
    repo_lead.team = Some("crew".into());
    repo_lead.role = Some("lead".into());
    repo_lead.lane = Some(checkout_lane(&cwd));
    repo_lead.mode = None;
    repo_lead.record = Some(Box::default());

    let plan_for = |lead: AgentState| {
        let restore_cfg = restore_cfg.clone();
        let agents = [lead];
        let action = LaneCase::new(LaneResumeSelector::Current, &agents)
            .current_root(&cwd)
            .restore(move || Ok(restore_cfg))
            .run()
            .expect("plan lane resume");
        let LaneResumeAction::RestoreClosed { plan, .. } = action else {
            panic!("expected RestoreClosed, got {action:?}");
        };
        assert_eq!(
            plan.recovery.entries.len(),
            1,
            "{:?}",
            plan.recovery.entries
        );
        let RecoveryEntry::Team(tab) = &plan.recovery.entries[0] else {
            panic!(
                "expected Team recovery entry, got {:?}",
                plan.recovery.entries[0]
            );
        };
        let cell = tab.layout.agent_cells().next().expect("lead cell");
        let prompt_text = cell
            .team_prompt
            .as_ref()
            .and_then(|tp| tp.files.first())
            .map(|src| match src {
                crate::config::PromptSource::Text { text, .. } => text.as_str(),
                crate::config::PromptSource::File(p) => p.to_str().unwrap_or_default(),
            })
            .unwrap_or_default()
            .to_owned();
        (cell.launch.profile.clone(), cell.launch.mode, prompt_text)
    };
    let (home_profile, home_mode, home_text) = plan_for(home_lead);
    let (repo_profile, repo_mode, repo_text) = plan_for(repo_lead);
    assert_eq!(home_profile.as_deref(), Some("crew.lead"));
    assert_eq!(home_mode, Some(PermissionMode::Ask));
    assert!(home_text.contains("Home crew body."), "{home_text}");
    assert_eq!(repo_profile.as_deref(), Some("~crew.lead"));
    assert_eq!(repo_mode, Some(PermissionMode::Yolo));
    assert!(repo_text.contains("Repo crew body."), "{repo_text}");
}

#[test]
fn lane_resume_restores_repo_team_with_non_role_cell_as_one_repo_tab() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::create_dir_all(home.path().join("teams")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/teams")).unwrap();
    std::fs::write(
        home.path().join("agents/reviewer.md"),
        "---\ndescription: Home reviewer\nharness: claude\n---\nHome reviewer.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("teams/crew.md"),
        "---\ndescription: Home crew\nleader: lead\nstages: [HomeStage]\nroles:\n  - role: lead\n    profile: reviewer\n    mode: ask\n    owns: [HomeStage]\n  - role: helper\n    profile: reviewer\n---\nHome crew body.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/agents/reviewer.md"),
        "---\ndescription: Repo reviewer\nharness: claude\n---\nRepo reviewer.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/teams/crew.md"),
        "---\ndescription: Repo crew\nlayout: \"lead, claude\"\nleader: lead\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: reviewer\n    mode: yolo\n    owns: [RepoStage]\n---\nRepo crew body.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    assert!(
        machine.notices.definition_errors.is_empty(),
        "{:?}",
        machine.notices.definition_errors
    );
    let restore_cfg =
        LaneRestoreConfig::load_with_roots(&machine, project.path(), home.path(), |_, _, _| None)
            .expect("lane restore config");

    let cwd = project.path().to_string_lossy().into_owned();
    let mut repo_lead = agent("claude", "repo-lead", &cwd, 1);
    repo_lead.profile = Some("~crew.lead".into());
    repo_lead.team = Some("crew".into());
    repo_lead.role = Some("lead".into());
    repo_lead.lane = Some(checkout_lane(&cwd));
    repo_lead.mode = None;
    repo_lead.record = Some(Box::default());

    let mut bare_cell = agent("claude", "repo-bare", &cwd, 2);
    bare_cell.profile = None;
    bare_cell.team = Some("crew".into());
    bare_cell.role = None;
    bare_cell.lane = Some(checkout_lane(&cwd));
    bare_cell.mode = None;
    bare_cell.record = Some(Box::default());

    let agents = [repo_lead, bare_cell];
    let action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root(&cwd)
        .restore(move || Ok(restore_cfg))
        .run()
        .expect("plan lane resume");
    let LaneResumeAction::RestoreClosed { plan, .. } = action else {
        panic!("expected RestoreClosed, got {action:?}");
    };
    assert_eq!(
        plan.recovery.entries.len(),
        1,
        "repo team with non-role cell must restore as one repo tab, got: {:?}",
        plan.recovery.entries
    );
    let RecoveryEntry::Team(tab) = &plan.recovery.entries[0] else {
        panic!("expected Team entry, got {:?}", plan.recovery.entries[0]);
    };
    assert!(
        tab.cohort
            .seeds
            .iter()
            .all(|seed| matches!(seed, CohortSeed::Resume(_))),
        "expected both cells resumed without fresh refill, got {:?}",
        tab.cohort.seeds
    );
    assert_eq!(tab.cohort.seeds.len(), 2);
    let lead_cell = tab.layout.agent_cells().next().expect("lead cell");
    assert_eq!(lead_cell.launch.profile.as_deref(), Some("~crew.lead"));
    assert_eq!(lead_cell.launch.mode, Some(PermissionMode::Yolo));
}

#[test]
fn lane_resume_refuses_home_fallback_when_repo_cohort_team_is_held_or_removed() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::create_dir_all(home.path().join("teams")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/teams")).unwrap();
    std::fs::write(
        home.path().join("agents/reviewer.md"),
        "---\ndescription: Home reviewer\nharness: claude\n---\nHome reviewer.\n",
    )
    .unwrap();
    std::fs::write(
        home.path().join("teams/crew.md"),
        "---\ndescription: Home crew\nleader: lead\nstages: [HomeStage]\nroles:\n  - role: lead\n    profile: reviewer\n    mode: ask\n    owns: [HomeStage]\n  - role: helper\n    profile: reviewer\n---\nHome crew body.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/teams/crew.md"),
        "---\ndescription: Repo crew\nleader: lead\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: reviewer\n    mode: yolo\n    owns: [RepoStage]\n  - role: helper\n    profile: reviewer\n---\nRepo crew body.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    assert!(
        machine.notices.definition_errors.is_empty(),
        "{:?}",
        machine.notices.definition_errors
    );
    let cwd = project.path().to_string_lossy().into_owned();
    let mut repo_lead = agent("claude", "repo-lead", &cwd, 1);
    repo_lead.profile = Some("~crew.lead".into());
    repo_lead.team = Some("crew".into());
    repo_lead.role = Some("lead".into());
    repo_lead.lane = Some(checkout_lane(&cwd));
    repo_lead.record = Some(Box::default());
    let agents = [repo_lead];

    let held_cfg =
        LaneRestoreConfig::load_with_roots(&machine, project.path(), home.path(), |_, _, _| None)
            .expect("held lane restore config");
    let held_action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root(&cwd)
        .restore(move || Ok(held_cfg))
        .run()
        .expect("plan held lane resume");
    let LaneResumeAction::RestoreClosed {
        plan: held_plan, ..
    } = held_action
    else {
        panic!("expected RestoreClosed while held, got {held_action:?}");
    };
    assert!(
        held_plan
            .recovery
            .entries
            .iter()
            .all(|entry| !matches!(entry, RecoveryEntry::Team(_))),
        "held repo cohort must not restore as home team: {:?}",
        held_plan.recovery.entries
    );
    assert!(
        held_plan
            .recovery
            .warnings
            .iter()
            .any(|warning| warning.contains("held (new)")
                && warning.contains("rimz trust grant team:crew")),
        "expected trust warning for held repo cohort, got: {:?}",
        held_plan.recovery.warnings
    );

    std::fs::remove_file(project.path().join(".rimz/teams/crew.md")).unwrap();
    let gone_cfg =
        LaneRestoreConfig::load_with_roots(&machine, project.path(), home.path(), |_, _, _| None)
            .expect("gone lane restore config");
    let gone_action = LaneCase::new(LaneResumeSelector::Current, &agents)
        .current_root(&cwd)
        .restore(move || Ok(gone_cfg))
        .run()
        .expect("plan gone lane resume");
    let LaneResumeAction::RestoreClosed {
        plan: gone_plan, ..
    } = gone_action
    else {
        panic!("expected RestoreClosed after removal, got {gone_action:?}");
    };
    assert!(
        gone_plan
            .recovery
            .entries
            .iter()
            .all(|entry| !matches!(entry, RecoveryEntry::Team(_))),
        "removed repo cohort must not restore as home team: {:?}",
        gone_plan.recovery.entries
    );
    assert!(
        gone_plan
            .recovery
            .warnings
            .iter()
            .any(|warning| warning.contains("repository team `crew`")),
        "expected missing repository team warning, got: {:?}",
        gone_plan.recovery.warnings
    );
}

#[test]
fn lane_resume_explains_missing_home_team_without_blaming_broken_repo_team() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("agents")).unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/teams")).unwrap();
    std::fs::write(
        home.path().join("agents/reviewer.md"),
        "---\ndescription: Home reviewer\nharness: claude\n---\nHome reviewer.\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/teams/crew.md"),
        "---\ndescription: Broken repo crew\nleader: lead\nstages: [RepoStage]\nroles:\n  - role: lead\n    profile: repo_ghost\n    owns: [RepoStage]\n  - role: helper\n    profile: reviewer\n---\nBroken repo crew.\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), home.path()).unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&home.path().join("config.toml"), "", home.path())
            .unwrap();
    let cwd = project.path().to_string_lossy().into_owned();

    let mut home_lead = agent("claude", "home-lead", &cwd, 1);
    home_lead.profile = Some("crew.lead".into());
    home_lead.team = Some("crew".into());
    home_lead.role = Some("lead".into());
    home_lead.lane = Some(checkout_lane(&cwd));
    home_lead.record = Some(Box::default());
    let home_agents = [home_lead];
    let home_cfg =
        LaneRestoreConfig::load_with_roots(&machine, project.path(), home.path(), |_, _, _| None)
            .expect("lane restore config");
    let home_action = LaneCase::new(LaneResumeSelector::Current, &home_agents)
        .current_root(&cwd)
        .restore(move || Ok(home_cfg))
        .run()
        .expect("plan missing home team resume");
    let LaneResumeAction::RestoreClosed {
        plan: home_plan, ..
    } = home_action
    else {
        panic!("expected RestoreClosed, got {home_action:?}");
    };
    assert!(
        home_plan
            .recovery
            .warnings
            .iter()
            .any(|warning| warning.contains("no definition for team `crew`")),
        "missing home team should report no definition, got: {:?}",
        home_plan.recovery.warnings
    );
    assert!(
        home_plan
            .recovery
            .warnings
            .iter()
            .all(|warning| !warning.contains("repo_ghost")),
        "missing home team must not blame broken repo team, got: {:?}",
        home_plan.recovery.warnings
    );

    let mut repo_lead = agent("claude", "repo-lead", &cwd, 2);
    repo_lead.profile = Some("~crew.lead".into());
    repo_lead.team = Some("crew".into());
    repo_lead.role = Some("lead".into());
    repo_lead.lane = Some(checkout_lane(&cwd));
    repo_lead.record = Some(Box::default());
    let repo_agents = [repo_lead];
    let repo_cfg =
        LaneRestoreConfig::load_with_roots(&machine, project.path(), home.path(), |_, _, _| None)
            .expect("lane restore config");
    let repo_action = LaneCase::new(LaneResumeSelector::Current, &repo_agents)
        .current_root(&cwd)
        .restore(move || Ok(repo_cfg))
        .run()
        .expect("plan broken repo team resume");
    let LaneResumeAction::RestoreClosed {
        plan: repo_plan, ..
    } = repo_action
    else {
        panic!("expected RestoreClosed, got {repo_action:?}");
    };
    assert!(
        repo_plan
            .recovery
            .warnings
            .iter()
            .any(|warning| warning.contains("repo_ghost")),
        "broken repo team cohort should report repo failure, got: {:?}",
        repo_plan.recovery.warnings
    );
}

#[test]
fn continue_refill_builds_seat_request_only_for_fresh_seats_and_resumed_skips_it() {
    use crate::agents::{LaunchPreset, PermissionMode};
    use crate::config::{Isolation, Selection};
    use crate::harness::seat::SeatRequest;

    let profiles = toml::from_str::<ProfilesConfig>(
        r#"
        planner = { agent = "claude" }
        coder = { agent = "claude" }
        "#,
    )
    .unwrap();
    let mut planner_cell = crate::harness::spec::profile_cell("planner", &profiles).unwrap();
    planner_cell.launch.login = Some("work".parse().unwrap());
    planner_cell.launch.isolation = Some(Isolation::Scoped);
    let mut coder_cell = crate::harness::spec::profile_cell("coder", &profiles).unwrap();
    coder_cell.launch.login = Some("work".parse().unwrap());
    coder_cell.launch.isolation = Some(Isolation::Sandbox);
    let mut layout = LayoutSpec {
        columns: vec![
            crate::harness::spec::Column {
                rows: vec![crate::harness::spec::Cell::Agent(planner_cell)],
                stacked: false,
            },
            crate::harness::spec::Column {
                rows: vec![crate::harness::spec::Cell::Agent(coder_cell)],
                stacked: false,
            },
        ],
    };

    let resumed_labels: std::collections::BTreeSet<String> = ["acct:work", "heavy"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut resumed_planner = agent("claude", "plan-1", "/repo", 10);
    resumed_planner.profile = Some("planner".to_owned());
    resumed_planner.labels = resumed_labels.clone();
    let seeds = [
        CohortSeed::Resume(Box::new(resumed_planner)),
        CohortSeed::Fresh,
    ];
    let claude = crate::agents::resolve_harness("claude").unwrap();
    let overrides = ResumeOverrides {
        team: None,
        permission_mode: Some(PermissionMode::Yolo),
        preset: LaunchPreset {
            effort: Some(" high ".to_owned()),
            fast: Some(true),
            ..Default::default()
        },
        selection: Selection::default()
            .harness(Some(claude))
            .tier(Some(crate::config::tiers::ModelTier::Senior)),
    };
    let built_request =
        refill_seat_request(layout.agent_cells().nth(1).expect("coder cell"), &overrides);
    assert_eq!(
        built_request,
        SeatRequest {
            profile: Some("coder".to_owned()),
            harness: Some(claude),
            model: Some("senior".to_owned()),
            effort: Some("high".to_owned()),
            account: Some("work".parse().unwrap()),
            mode: Some(PermissionMode::Yolo),
            isolation: Some(Isolation::Sandbox),
            budget: None,
            timeout: None,
            max_turns: None,
            fast: Some(true),
        }
    );
    restore_routed_cells(&mut layout, &seeds, &profiles, None, &overrides).unwrap();
    let restored_planner = layout.agent_cells().next().expect("restored planner cell");
    assert_eq!(restored_planner.launch.labels, resumed_labels);
    let restored_coder = layout.agent_cells().nth(1).expect("restored coder cell");
    assert!(restored_coder.launch.labels.is_empty());
    assert_eq!(restored_coder.launch.mode, Some(PermissionMode::Yolo));
    assert_eq!(restored_coder.launch.effort.as_deref(), Some("high"));
    assert_eq!(restored_coder.launch.fast, Some(true));

    let droid_profiles = ProfilesConfig::default();
    let mut droid_layout = LayoutSpec::single(crate::harness::spec::Cell::agent(
        AgentKind::new_unchecked("droid"),
    ));
    let droid_resumed = agent("droid", "d1", "/repo", 5);
    let droid = crate::agents::resolve_harness("droid").unwrap();
    let droid_overrides = ResumeOverrides {
        selection: Selection::default().harness(Some(droid)),
        ..Default::default()
    };
    restore_routed_cells(
        &mut droid_layout,
        &[CohortSeed::Resume(Box::new(droid_resumed))],
        &droid_profiles,
        None,
        &droid_overrides,
    )
    .expect("resumed droid seat skips SeatRequest and check_pin");
    let mut fresh_droid_layout = LayoutSpec::single(crate::harness::spec::Cell::agent(
        AgentKind::new_unchecked("droid"),
    ));
    let fresh_droid_request = refill_seat_request(
        fresh_droid_layout.agent_cells().next().expect("droid cell"),
        &droid_overrides,
    );
    assert_eq!(
        fresh_droid_request,
        SeatRequest {
            profile: Some("droid".to_owned()),
            harness: Some(droid),
            ..Default::default()
        }
    );
    restore_routed_cells(
        &mut fresh_droid_layout,
        &[CohortSeed::Fresh],
        &droid_profiles,
        None,
        &droid_overrides,
    )
    .expect("fresh droid refill launches without check_pin refusal");
    let restored_droid = fresh_droid_layout
        .agent_cells()
        .next()
        .expect("restored droid cell");
    assert_eq!(restored_droid.kind.as_str(), "droid");
}

#[test]
fn lane_restore_plan_has_fresh_seats_distinguishes_fresh_refill_from_recorded_only() {
    let root = tempfile::tempdir().unwrap();

    let mut flat = agent("claude", "solo-1", "/repo", 10);
    set_trunk(&mut flat);
    let flat_action = LaneCase::new(
        LaneResumeSelector::Scope("#root".into()),
        std::slice::from_ref(&flat),
    )
    .current_root("/repo")
    .run()
    .unwrap();
    let LaneResumeAction::RestoreClosed {
        plan: flat_plan, ..
    } = flat_action
    else {
        panic!("expected flat RestoreClosed, got {flat_action:?}");
    };
    assert!(!flat_plan.has_fresh_seats());

    let full_agents = [
        split_member("plan-1", "planner", 10),
        split_member("code-1", "coder", 5),
    ];
    let full_restore = split_team_restore(root.path());
    let full_action = LaneCase::new(LaneResumeSelector::Current, &full_agents)
        .current_root("/lane")
        .restore(|| Ok(full_restore))
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed {
        plan: full_plan, ..
    } = full_action
    else {
        panic!("expected full team RestoreClosed, got {full_action:?}");
    };
    assert!(!full_plan.has_fresh_seats());

    let partial_agents = [split_member("plan-1", "planner", 10)];
    let partial_restore = split_team_restore(root.path());
    let partial_action = LaneCase::new(LaneResumeSelector::Current, &partial_agents)
        .current_root("/lane")
        .restore(|| Ok(partial_restore))
        .run()
        .unwrap();
    let LaneResumeAction::RestoreClosed {
        plan: partial_plan, ..
    } = partial_action
    else {
        panic!("expected partial team RestoreClosed, got {partial_action:?}");
    };
    assert!(partial_plan.has_fresh_seats());
}
