use super::*;
use crate::harness::launch::ExecIdentity;
use jiff::Timestamp;

#[test]
fn only_the_parent_can_resolve_an_ended_child_for_resume() {
    let parent = AgentState::stub("claude", "parent", crate::agents::AgentStatus::Running);
    let peer = AgentState::stub("claude", "peer", crate::agents::AgentStatus::Running);
    let mut child = AgentState::stub("codex", "child", crate::agents::AgentStatus::Success);
    child.name = Some("otter".to_owned());
    child.parent_agent_id = Some(parent.agent_id.clone());
    child.parent_agent_kind = Some(parent.kind.clone());
    child.launch_depth = Some(1);
    child.ended_at = Some(Timestamp::now());
    let mut agents = vec![parent.clone(), peer.clone(), child];
    let context = crate::address::AddressContext {
        channel: None,
        origin: crate::address::ChannelOrigin::Stamped,
    };
    assert!(ended_child(&agents, &parent, "@otter", None, &context).is_some());
    assert!(ended_child(&agents, &peer, "@otter", None, &context).is_none());
    assert!(ended_child(&agents, &agents[2], "@otter", None, &context).is_none());
    assert!(ended_child(&agents, &parent, "@missing", None, &context).is_none());
    agents[2].ended_at = None;
    assert!(ended_child(&agents, &parent, "@otter", None, &context).is_none());
}

#[test]
fn resumed_child_reuses_newest_run_and_preserves_keep_and_lineage() {
    let mut child = AgentState::stub("claude", "child", crate::agents::AgentStatus::Success);
    child.name = Some("otter".to_owned());
    child.launch_id = Some("launch_child".into());
    child.parent_agent_id = Some("parent".into());
    child.parent_agent_kind = Some(child.kind.clone());
    child.launch_depth = Some(1);
    child.worktree_path = Some("/tmp/project".to_owned());
    child.record = Some(Box::new(
        serde_json::from_value(serde_json::json!({
            "model": null, "effort": null, "agent": null,
            "loop_section": "The original loop fire"
        }))
        .unwrap(),
    ));
    let mut posture = crate::harness::resume::resolve_posture(
        PostureRequest {
            record: child.record.as_deref(),
            profile: None,
            kind: &child.kind,
            stamped_mode: None,
            stamped_tier: None,
            stamped_middleware: None,
            stamped_labels: None,
        },
        &Default::default(),
        None,
    );
    posture.launch.args = vec!["--model".to_owned(), "opus".to_owned()];
    posture.launch.system_prompt_file = Some("/prompts/coder.md".into());
    posture.launch.append_system_prompt_files = vec!["/prompts/extra.md".into()];
    posture.launch.team_prompt = Some(crate::harness::team_prompt::TeamPrompt {
        consensus: crate::harness::team_prompt::Consensus::BuiltIn,
        files: vec!["/prompts/team.md".into()],
    });
    posture.launch.skills = Some(vec!["merge".parse().unwrap()]);
    posture.launch.allowed_tools = Some(vec!["Bash(git *)".parse().unwrap()]);
    posture.launch.isolation_default = Some(crate::config::Isolation::Scoped);
    let mut older = RunRecord::new(
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/project")),
        child.kind.clone(),
        crate::agents::PermissionMode::Auto,
        "task".to_owned(),
        PathBuf::from("/tmp/project"),
    );
    older.agent_id = Some(child.agent_id.clone());
    older.started_at = "2026-01-01T00:00:00Z".parse().unwrap();
    let mut newer = older.clone();
    newer.run_id = crate::RunId::new();
    newer.started_at = "2026-01-01T00:01:00Z".parse().unwrap();
    newer.result_file = Some(PathBuf::from("/state/tmp/parent/otter.output"));
    for keep in [false, true] {
        newer.keep = keep;
        // As `rimz subagents` writes it: its pane cleans up unless the child is kept.
        newer.self_cleanup = !keep;
        let runs = [newer.clone(), older.clone()];
        let run = newest_run_for_child(&runs, &child).unwrap();
        let request = resume_request(
            &child,
            run,
            &posture,
            ExecAction::Resume {
                session_id: child.agent_id.to_string(),
                extra_args: Vec::new(),
            },
            Some("work".parse().unwrap()),
            None,
        );
        assert_eq!(
            request,
            ExecRequest {
                result_file: newer.result_file.clone(),
                unload_wake: None,
                discarded_legacy_agent: None,
                degraded_to_bare: false,
                kind: child.kind.clone(),
                action: ExecAction::Resume {
                    session_id: child.agent_id.to_string(),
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
                isolation_default: posture.launch.isolation_default,
                provider_account: crate::harness::launch::ProviderAccountState::Unbound,
                run_id: Some(newer.run_id.clone()),
                worktree_path: None,
                close_pane_on_exit: !keep,
                exit_on_run_completion: !keep,
                subagent: true,
                continue_session: false,
                no_continue: false,
                follow_up_message: None,
                reminder_section: Some(crate::harness::launch::ReminderSection::Loop(
                    "The original loop fire".into()
                )),
                identity: ExecIdentity {
                    row_key: None,
                    resume_model_override: false,
                    name: Some("otter".to_owned()),
                    name_explicit: true,
                    launch_id: Some("launch_child".to_owned()),
                    params: crate::agents::LaunchParams {
                        parent_agent_id: child.parent_agent_id.clone(),
                        parent_agent_kind: child.parent_agent_kind.clone(),
                        launch_depth: Some(1),
                        login: Some("work".parse().unwrap()),
                        mode: posture.launch.mode,
                        record: posture.launch.record.clone(),
                        lane: child.lane.clone(),
                        ..Default::default()
                    },
                },
            }
        );
    }
}

#[test]
fn child_posture_and_resume_request_replay_labels_unchanged() {
    let mut child = AgentState::stub("claude", "child", crate::agents::AgentStatus::Success);
    child.name = Some("otter".to_owned());
    child.launch_id = Some("launch_child".into());
    child.parent_agent_id = Some("parent".into());
    child.parent_agent_kind = Some(child.kind.clone());
    child.launch_depth = Some(1);
    child.worktree_path = Some("/tmp/project".to_owned());
    let labels: std::collections::BTreeSet<String> = ["acct:work", "heavy"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    child.labels = labels.clone();
    child.record = Some(Box::new(crate::agents::LaunchRecord {
        model: Some("sonnet".into()),
        ..Default::default()
    }));
    let launch = crate::config::effective::LaunchAgents::from_test_teams(Default::default());
    let posture = child_posture(&child, &launch, &Default::default());
    assert_eq!(posture.launch.labels, labels);
    let mut run = RunRecord::new(
        crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/project")),
        child.kind.clone(),
        crate::agents::PermissionMode::Auto,
        "task".to_owned(),
        PathBuf::from("/tmp/project"),
    );
    run.agent_id = Some(child.agent_id.clone());
    let request = resume_request(
        &child,
        &run,
        &posture,
        ExecAction::Resume {
            session_id: child.agent_id.to_string(),
            extra_args: Vec::new(),
        },
        None,
        None,
    );
    assert_eq!(request.identity.params.labels, labels);
}

#[test]
fn child_resume_resolves_recorded_agent_override_from_agents_table() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("subagents")).unwrap();
    std::fs::write(
        root.path().join("agents/claude.md"),
        "---\ndescription: Claude base\n---\nClaude house prompt.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/codex.md"),
        "---\ndescription: Codex base\n---\nCodex house prompt.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/astra.md"),
        "---\ndescription: Astra\nharness: codex\nmodel: astra\neffort: low\ntools: [Bash, Read]\n---\nAstra craft.\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("subagents/advisor.md"),
        "---\ndescription: Advisor\nharness: claude\nmodel: opus\neffort: high\ntools: [Read]\n---\nAdvise carefully.\n",
    )
    .unwrap();
    let machine =
        crate::config::MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path())
            .unwrap();
    let launch =
        crate::config::effective::load_with_roots(&machine, root.path(), root.path()).unwrap();
    let mut child = AgentState::stub("codex", "child", crate::agents::AgentStatus::Success);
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

    let posture = child_posture(&child, &launch, &Default::default());

    assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
    assert_eq!(posture.launch.model.as_deref(), Some("astra"));
    assert_eq!(posture.launch.effort.as_deref(), Some("high"));
    let prompt_files: Vec<String> = posture
        .launch
        .system_prompt_file
        .iter()
        .chain(&posture.launch.append_system_prompt_files)
        .map(|src| src.origin().display().to_string())
        .collect();
    assert!(
        prompt_files.iter().any(|p| p.ends_with("agents/codex.md")),
        "{prompt_files:?}"
    );
    assert!(
        prompt_files
            .iter()
            .any(|p| p.ends_with("subagents/advisor.md")),
        "{prompt_files:?}"
    );
    assert!(
        !prompt_files.iter().any(|p| p.ends_with("agents/claude.md")),
        "{prompt_files:?}"
    );
    assert!(
        !prompt_files.iter().any(|p| p.ends_with("agents/astra.md")),
        "{prompt_files:?}"
    );
}

#[test]
fn child_resume_replays_recorded_code_mode_over_differing_profile() {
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
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("subagents")).unwrap();
        std::fs::write(
            root.path().join("subagents/advisor.md"),
            format!("---\ndescription: Advisor\nharness: codex\ncode-mode: {profile_cm}\n---\n"),
        )
        .unwrap();
        let machine = crate::config::MachineConfig::parse_text(
            &root.path().join("config.toml"),
            "",
            root.path(),
        )
        .unwrap();
        let launch =
            crate::config::effective::load_with_roots(&machine, root.path(), root.path()).unwrap();
        let mut child = AgentState::stub("codex", "child", crate::agents::AgentStatus::Success);
        child.profile = Some("advisor".into());
        child.parent_agent_id = Some("parent".into());
        child.parent_agent_kind = Some(crate::ids::AgentKind::new_unchecked("claude"));
        child.launch_depth = Some(1);
        child.record = recorded.map(|code_mode| {
            Box::new(crate::agents::LaunchRecord {
                code_mode,
                ..Default::default()
            })
        });

        let posture = child_posture(&child, &launch, &Default::default());
        assert!(posture.degraded.is_none(), "{:?}", posture.degraded);
        let run = RunRecord::new(
            crate::ids::WorkspaceId::from_project_root(root.path()),
            child.kind.clone(),
            crate::agents::PermissionMode::Auto,
            "task".to_owned(),
            root.path().to_path_buf(),
        );
        let req = resume_request(
            &child,
            &run,
            &posture,
            ExecAction::Resume {
                session_id: child.agent_id.to_string(),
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
fn a_limit_failure_refuses_until_its_recorded_refill_on_the_same_login_when_no_window_reads_spent()
{
    use crate::store::run::{LimitFailure, LimitFailureCause};

    let dir = tempfile::tempdir().unwrap();
    let workspace_id = crate::ids::WorkspaceId::from_project_root(dir.path());
    let store = Store::open(
        crate::disk::paths::StatePaths::under(workspace_id.clone(), &dir.path().join("state"))
            .unwrap(),
        crate::disk::paths::RuntimePaths::under(workspace_id.clone(), &dir.path().join("rt"))
            .unwrap(),
    )
    .unwrap();
    let mut child = AgentState::stub("claude", "child", crate::agents::AgentStatus::Failed);
    child.name = Some("otter".to_owned());
    let now = Timestamp::now();
    let failed = |cause, refill_at| {
        let mut run = RunRecord::new(
            workspace_id.clone(),
            child.kind.clone(),
            crate::agents::PermissionMode::Auto,
            "task".to_owned(),
            PathBuf::from("/tmp/project"),
        );
        run.limit_failure = Some(LimitFailure {
            cause,
            refill_at,
            label: None,
            refill_stated: false,
        });
        run
    };
    let ahead = Some(now + std::time::Duration::from_secs(2 * 3600 - 30));
    let refusal = limit_refusal(
        &store,
        &child,
        &failed(LimitFailureCause::RefillKnown, ahead),
    )
    .expect("a refill recorded ahead refuses the message");
    assert!(
        refusal.starts_with("not sent: @otter's provider limit refills in 2h00m (at ")
            && refusal.ends_with("; send it again then."),
        "{refusal}"
    );
    for run in [
        failed(
            LimitFailureCause::RefillKnown,
            Some(now - std::time::Duration::from_secs(60)),
        ),
        failed(LimitFailureCause::RefillUnknown, None),
    ] {
        assert_eq!(limit_refusal(&store, &child, &run), None);
    }

    // `limit_refusal` checks only the child's own login regardless of the room's account.
    child.login = Some("personal".parse().unwrap());
    let refusal = limit_refusal(
        &store,
        &child,
        &failed(LimitFailureCause::RefillKnown, ahead),
    )
    .expect("a child on a named account still checks its own recorded refill");
    assert!(
        refusal.starts_with("not sent: @otter's provider limit refills in 2h00m (at "),
        "{refusal}"
    );
}

#[test]
fn a_recorded_refill_yields_on_the_same_login_to_a_newer_available_read_or_identity_switch() {
    use crate::agents::account::{
        AccountStamps, AccountsCache, ProviderRecord, RateLimitCacheEntry, RateLimitsCache,
    };
    use crate::store::run::{LimitFailure, LimitFailureCause};
    use std::time::Duration;

    let now = Timestamp::now();
    let failed_at = now - Duration::from_secs(600);
    let mut child = AgentState::stub("claude", "child", crate::agents::AgentStatus::Failed);
    child.name = Some("otter".to_owned());
    let key = child.login_key();
    // An available 5-hour window observed `read_secs_ago`, and a login whose identity last
    // switched `floor_secs_ago`; with `stated`, the window reads 99% (Antigravity's read of a
    // spent quota) and the failure recorded the refill its stop stated, past the hold limit; with
    // `spent`, the window is spent and resets an hour out, before the recorded refill.
    let refusal = |read_secs_ago: u64, floor_secs_ago: Option<u64>, stated: bool, spent: bool| {
        let dir = tempfile::tempdir().unwrap();
        let workspace_id = crate::ids::WorkspaceId::from_project_root(dir.path());
        let runtime =
            crate::disk::paths::RuntimePaths::under(workspace_id.clone(), &dir.path().join("rt"))
                .unwrap();
        let store = Store::open(
            crate::disk::paths::StatePaths::under(workspace_id.clone(), &dir.path().join("state"))
                .unwrap(),
            runtime.clone(),
        )
        .unwrap();
        crate::disk::atomic::write_temp_then_rename_cache(
            &RateLimitsCache::shared_path(&runtime),
            &RateLimitsCache {
                entries: [(
                    key.clone().into(),
                    RateLimitCacheEntry {
                        limits: crate::agents::AgentRateLimits {
                            windows: vec![crate::agents::RateLimitWindow {
                                used_percentage: Some(match (spent, stated) {
                                    (true, _) => 100,
                                    (false, true) => 99,
                                    (false, false) => 20,
                                }),
                                resets_at: Some(
                                    now + Duration::from_secs(if spent { 3600 } else { 3 * 3600 }),
                                ),
                                duration_mins: Some(300),
                                observed_at: Some(now - Duration::from_secs(read_secs_ago)),
                                ..Default::default()
                            }],
                        },
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            },
        )
        .unwrap();
        crate::disk::atomic::write_temp_then_rename_cache(
            &runtime.shared_accounts_path(),
            &AccountsCache {
                logins: [(
                    key.clone(),
                    ProviderRecord {
                        consecutive_failures: 0,
                        version_probed_at_ms: None,
                        inputs_stamp: None,
                        profile: None,
                        probe_error: None,
                        login: None,
                        probed_at_ms: 1,
                        ok: true,
                        account: None,
                        login_at_ms: None,
                        stamps: AccountStamps {
                            floor_at_ms: floor_secs_ago.map(|secs| {
                                u64::try_from((now - Duration::from_secs(secs)).as_millisecond())
                                    .unwrap()
                            }),
                            ..Default::default()
                        },
                        live_credentials: Default::default(),
                    },
                )]
                .into(),
            },
        )
        .unwrap();
        let mut run = RunRecord::new(
            workspace_id,
            child.kind.clone(),
            crate::agents::PermissionMode::Auto,
            "task".to_owned(),
            PathBuf::from("/tmp/project"),
        );
        run.completed_at = Some(failed_at);
        run.limit_failure = Some(LimitFailure {
            cause: if stated {
                LimitFailureCause::BeyondHoldLimit
            } else {
                LimitFailureCause::RefillKnown
            },
            refill_at: Some(now + Duration::from_secs(2 * 3600)),
            label: None,
            refill_stated: stated,
        });
        limit_refusal(&store, &child, &run)
    };

    assert!(
        refusal(1200, None, false, false).is_some(),
        "quota available before the failure predates the limit"
    );
    assert!(
        refusal(1200, Some(1800), false, false).is_some(),
        "an identity switch before the failure changes nothing"
    );
    assert_eq!(
        refusal(60, None, false, false),
        None,
        "quota available in a read newer than the failure"
    );
    assert_eq!(
        refusal(1200, Some(300), false, false),
        None,
        "the login switched identity since the failure"
    );
    assert!(
        refusal(60, None, true, false).is_some(),
        "a stated refill outlasts a newer read showing quota available"
    );
    for (read_secs_ago, floor_secs_ago) in [(1200, 300), (60, 300)] {
        assert_eq!(
            refusal(read_secs_ago, Some(floor_secs_ago), true, false),
            None,
            "an identity switch since the failure clears a stated refill: read {read_secs_ago}s ago"
        );
    }
    let refill_wait = |refusal: Option<String>| {
        refusal.and_then(|text| {
            Some(
                text.split("refills in ")
                    .nth(1)?
                    .split(" (at ")
                    .next()?
                    .to_owned(),
            )
        })
    };
    assert_eq!(
        refill_wait(refusal(60, None, true, true)).as_deref(),
        Some("2h00m"),
        "with no switch, the later of a spent read's reset and a stated refill holds"
    );
    assert_eq!(
        refill_wait(refusal(60, Some(300), true, true)).as_deref(),
        Some("1h00m"),
        "an identity switch since the failure clears a stated refill beside a spent read, whose \
         own reset still refuses"
    );
}

struct ReopenFixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    cwd: PathBuf,
    workspace: ResolvedWorkspace,
    store: Store,
    parent_pane: crate::ids::PaneId,
    child: AgentState,
    run: RunRecord,
}

impl ReopenFixture {
    fn new(
        parent_mode: Option<crate::agents::PermissionMode>,
        parent_isolation: Option<crate::config::Isolation>,
    ) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("reopen")
            .tempdir_in("/tmp")
            .unwrap();
        let home = dir.path().join("home");
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let ambient = BTreeMap::from([("HOME".to_owned(), home.display().to_string())]);
        crate::agents::find_definition("claude")
            .unwrap()
            .managed_integration()
            .unwrap()
            .install(&ambient, Default::default())
            .unwrap();
        let workspace_id = crate::ids::WorkspaceId::from_project_root(&cwd);
        let paths =
            crate::StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap();
        let runtime =
            crate::RuntimePaths::under(workspace_id.clone(), &dir.path().join("rt")).unwrap();
        paths.ensure_dirs().unwrap();
        runtime.ensure_dirs().unwrap();
        let store = Store::open(paths.clone(), runtime).unwrap();
        let workspace = ResolvedWorkspace {
            workspace_id: workspace_id.clone(),
            project_root: cwd.clone(),
            cwd_project_root: None,
            root_class: crate::workspace::RootClass::Directory,
            worktree_root: cwd.clone(),
            worktree_branch: None,
            session_name: "room".to_owned(),
            mux_hint: Some(crate::ids::MuxName::Tmux),
        };
        let parent_kind = crate::ids::AgentKind::new_unchecked("claude");
        let parent_id = crate::ids::AgentSessionId::from("parent-1");
        let parent_pane = crate::ids::PaneId::parse("tmux:%1").unwrap();
        let mut parent_obs = crate::agents::AgentLifecycleObservation::new(
            Some(parent_id.clone()),
            crate::agents::LifecycleSignal::Registered,
        );
        parent_obs.agent_name = Some("parent".to_owned());
        parent_obs.worktree_path = Some(cwd.display().to_string());
        parent_obs.launch.mode = parent_mode;
        store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                workspace_id.clone(),
                "room",
                parent_kind.as_str(),
                "SessionStart",
                &parent_obs,
            ))
            .unwrap();
        store
            .attach_agent_pane(
                &parent_kind,
                &parent_id,
                Some(&parent_id),
                &crate::ids::LoginName::default(),
                "room",
                &parent_pane,
                crate::pane::RuntimeOwner::new(
                    crate::pane::RuntimeOwnerKind::Agent,
                    "parent",
                    999_991,
                    None,
                ),
                None,
                parent_isolation,
                Some(&parent_obs.launch),
            )
            .unwrap();

        let child_kind = crate::ids::AgentKind::new_unchecked("claude");
        let child_id = crate::ids::AgentSessionId::from("child-1");
        let child_launch = crate::ids::AgentSessionId::from("launch-child-1");
        let transcript = home.join(".claude/projects/test/child-1.jsonl");
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(&transcript, "{\"type\":\"user\"}\n").unwrap();

        let mut child_obs = crate::agents::AgentLifecycleObservation::new(
            Some(child_id.clone()),
            crate::agents::LifecycleSignal::Registered,
        );
        child_obs.launch_id = Some(child_launch.clone());
        child_obs.agent_name = Some("otter".to_owned());
        child_obs.worktree_path = Some(cwd.display().to_string());
        child_obs.transcript_path = Some(transcript.display().to_string());
        child_obs.launch.parent_agent_id = Some(parent_id.clone());
        child_obs.launch.parent_agent_kind = Some(parent_kind.clone());
        child_obs.launch.launch_depth = Some(1);
        child_obs.launch.mode = Some(crate::agents::PermissionMode::Auto);
        store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                workspace_id.clone(),
                "room",
                child_kind.as_str(),
                "SessionStart",
                &child_obs,
            ))
            .unwrap();
        store
            .attach_agent_pane(
                &child_kind,
                &child_id,
                Some(&child_launch),
                &crate::ids::LoginName::default(),
                "room",
                &crate::ids::PaneId::parse("tmux:%9").unwrap(),
                crate::pane::RuntimeOwner::new(
                    crate::pane::RuntimeOwnerKind::Agent,
                    "otter",
                    999_990,
                    None,
                ),
                None,
                None,
                Some(&child_obs.launch),
            )
            .unwrap();
        let mut child_end = crate::agents::AgentLifecycleObservation::new(
            Some(child_id.clone()),
            crate::agents::LifecycleSignal::Ended,
        );
        child_end.launch_id = Some(child_launch.clone());
        store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                workspace_id.clone(),
                "room",
                child_kind.as_str(),
                "SessionEnd",
                &child_end,
            ))
            .unwrap();

        let mut run = RunRecord::new(
            workspace_id,
            child_kind,
            crate::agents::PermissionMode::Auto,
            "investigate".to_owned(),
            cwd.clone(),
        );
        run.agent_id = Some(child_id.clone());
        run.agent_name = Some("otter".to_owned());
        run.status = crate::store::run::RunStatus::Completed;
        run.completed_at = Some(Timestamp::now());
        crate::harness::run::create(&paths, &run).unwrap();

        let audit = store
            .runtime_projection(crate::RuntimeScope::Audit)
            .unwrap();
        let child = audit
            .agents
            .into_iter()
            .find(|agent| agent.agent_id == child_id)
            .unwrap();
        Self {
            _dir: dir,
            home,
            cwd,
            workspace,
            store,
            parent_pane,
            child,
            run,
        }
    }

    fn ambient(&self) -> std::collections::BTreeMap<String, String> {
        std::collections::BTreeMap::from([("HOME".to_owned(), self.home.display().to_string())])
    }

    fn live_parent_pane(&self) -> crate::pane::PaneRef {
        let mut pane = crate::pane::PaneRef::from_id(self.parent_pane.clone());
        pane.session_name = "room".to_owned();
        pane.view_name = Some("work".to_owned());
        pane
    }

    fn bind_child_in_store(&self) {
        let launch_id = self.child.launch_id.as_ref().unwrap();
        self.store
            .attach_agent_pane(
                &self.child.kind,
                &self.child.agent_id,
                Some(launch_id),
                &crate::ids::LoginName::default(),
                "room",
                &crate::ids::PaneId::parse("tmux:%2").unwrap(),
                crate::pane::RuntimeOwner::new(
                    crate::pane::RuntimeOwnerKind::Agent,
                    "otter",
                    999_992,
                    None,
                ),
                None,
                None,
                None,
            )
            .unwrap();
        let mut resumed = crate::agents::AgentLifecycleObservation::new(
            Some(self.child.agent_id.clone()),
            crate::agents::LifecycleSignal::Registered,
        );
        resumed.launch_id = Some(launch_id.clone());
        self.store
            .append_event(&crate::EventEnvelope::agent_lifecycle(
                self.workspace.workspace_id.clone(),
                "room",
                self.child.kind.as_str(),
                "rimz.agent-resumed",
                &resumed,
            ))
            .unwrap();
    }
}

#[test]
fn reopen_child_opens_in_parent_zone_without_queuing_message_and_keeps_run_and_lineage() {
    let fixture = ReopenFixture::new(
        Some(crate::agents::PermissionMode::Auto),
        Some(crate::config::Isolation::Host),
    );
    let store_clone = Store::open(
        fixture.store.paths().clone(),
        fixture.store.runtime_paths().clone(),
    )
    .unwrap();
    let workspace_id = fixture.workspace.workspace_id.clone();
    let child_kind = fixture.child.kind.clone();
    let child_id = fixture.child.agent_id.clone();
    let launch_id = fixture.child.launch_id.clone().unwrap();
    let backend = crate::launcher::test_backend::Backend {
        listed: Some(vec![fixture.live_parent_pane()]),
        split_ok: true,
        on_open: Some(Box::new(move || {
            store_clone
                .attach_agent_pane(
                    &child_kind,
                    &child_id,
                    Some(&launch_id),
                    &crate::ids::LoginName::default(),
                    "room",
                    &crate::ids::PaneId::parse("tmux:%2").unwrap(),
                    crate::pane::RuntimeOwner::new(
                        crate::pane::RuntimeOwnerKind::Agent,
                        "otter",
                        999_992,
                        None,
                    ),
                    None,
                    None,
                    None,
                )
                .unwrap();
            let mut resumed = crate::agents::AgentLifecycleObservation::new(
                Some(child_id.clone()),
                crate::agents::LifecycleSignal::Registered,
            );
            resumed.launch_id = Some(launch_id.clone());
            store_clone
                .append_event(&crate::EventEnvelope::agent_lifecycle(
                    workspace_id.clone(),
                    "room",
                    child_kind.as_str(),
                    "rimz.agent-resumed",
                    &resumed,
                ))
                .unwrap();
        })),
        ..Default::default()
    };

    let outcome = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        false,
        None,
        crate::config::MachineConfig::default(),
        &fixture.ambient(),
        &backend,
        std::time::Duration::from_millis(200),
        &mut crate::launcher::Unattended,
    )
    .unwrap();

    assert_eq!(outcome, ReopenChildOutcome::Reopened);
    let splits = backend.splits.lock().unwrap();
    assert_eq!(splits.len(), 1);
    assert_eq!(
        splits[0].target,
        crate::mux::SplitTarget::SessionPane {
            session_name: "room".to_owned(),
            pane_id: fixture.parent_pane.clone(),
        }
    );
    assert!(!splits[0].focus);
    assert!(
        fixture.store.list_messages().unwrap().is_empty(),
        "reopen must not queue any message"
    );
    let run = crate::harness::run::load(fixture.store.paths(), &fixture.run.run_id).unwrap();
    assert_eq!(run.status, crate::store::run::RunStatus::Completed);
    assert_eq!(run.keep, fixture.run.keep);
}

#[derive(Default)]
struct CaptureNotices(Vec<String>);

impl crate::launcher::Interaction for CaptureNotices {
    fn cross_repo(&mut self, _workspace: &ResolvedWorkspace) -> Result<bool> {
        Ok(false)
    }

    fn unmanaged_checkout(&mut self, _name: &str, _cwd: &std::path::Path) -> Result<bool> {
        Ok(false)
    }

    fn notice(&mut self, notice: crate::launcher::Notice<'_>) -> Result<()> {
        if let Some(line) = notice.line() {
            self.0.push(line);
        }
        Ok(())
    }
}

#[test]
fn reopen_child_caps_mode_and_isolation_from_parent_record_not_ambient_env() {
    use crate::config::Isolation::{Host, Sandbox, Scoped};
    let mut fixture = ReopenFixture::new(Some(crate::agents::PermissionMode::Auto), Some(Sandbox));
    let backend = crate::launcher::test_backend::Backend {
        listed: Some(vec![fixture.live_parent_pane()]),
        split_ok: true,
        ..Default::default()
    };
    fixture.child.mode = Some(crate::agents::PermissionMode::Yolo);
    let err = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        false,
        None,
        crate::config::MachineConfig::default(),
        &fixture.ambient(),
        &backend,
        std::time::Duration::from_millis(50),
        &mut crate::launcher::Unattended,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("exceeds parent mode"),
        "expected parent mode cap refusal, got: {err}"
    );
    assert!(backend.splits.lock().unwrap().is_empty());

    fixture.child.mode = Some(crate::agents::PermissionMode::Auto);
    for child_isolation in [Host, Scoped] {
        fixture.child.isolation = Some(child_isolation);
        let err = reopen_child_with(
            &fixture.workspace,
            &fixture.store,
            &fixture.child,
            false,
            None,
            crate::config::MachineConfig::default(),
            &fixture.ambient(),
            &backend,
            std::time::Duration::from_millis(50),
            &mut crate::launcher::Unattended,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("sandbox parent")
                && err.contains(&format!("--isolation {child_isolation}"))
                && !err.contains("a subagent never runs looser than its parent"),
            "expected sandbox parent isolation cap refusal for {child_isolation}, got: {err}"
        );
    }
    fixture.child.isolation = None;
    let mut notices = CaptureNotices::default();
    let err = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        true,
        None,
        crate::config::MachineConfig::default(),
        &fixture.ambient(),
        &backend,
        std::time::Duration::from_millis(50),
        &mut notices,
    )
    .unwrap_err()
    .to_string();
    assert!(
        notices.0.iter().any(|line| {
            line.contains("runs sandbox: machine policy asks for host isolation")
                && !line.contains("a subagent never runs looser than its parent")
        }),
        "expected sandbox clamp notice, got: {:?}",
        notices.0
    );
    assert!(
        err.contains("supervised resume refused"),
        "agent-called reopen must run unattended folder-trust preflight, got: {err}"
    );
    assert!(backend.splits.lock().unwrap().is_empty());

    // A scoped parent imposes no isolation cap at reopen or parent-message resume.
    let mut scoped_fixture =
        ReopenFixture::new(Some(crate::agents::PermissionMode::Auto), Some(Scoped));
    let audit = scoped_fixture
        .store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap();
    let parent = crate::address::launched_parent(&audit.agents, &scoped_fixture.child)
        .unwrap()
        .clone();
    for (child_isolation, expected_capped) in [(Some(Host), Some(Host)), (None, None)] {
        scoped_fixture.child.isolation = child_isolation;
        let mut notices = CaptureNotices::default();
        let prepared = prepare_child_resume(
            &scoped_fixture.workspace,
            &scoped_fixture.store,
            &scoped_fixture.child,
            &parent,
            Some(Scoped),
            None,
            None,
            false,
            std::sync::Arc::new(crate::config::MachineConfig::default()),
            &scoped_fixture.ambient(),
            &mut notices,
        )
        .unwrap_or_else(|err| {
            panic!("scoped parent must allow child isolation {child_isolation:?}: {err:#}")
        });
        assert_eq!(prepared.capped_isolation, expected_capped);
        assert_eq!(prepared.request.identity.params.isolation, expected_capped);
        assert!(
            notices.0.iter().all(|line| !line.contains("isolation")),
            "scoped parent must emit no isolation clamp notice, got: {:?}",
            notices.0
        );
    }

    // Under a sandbox parent, a default host child clamps to sandbox on prepare_child_resume.
    let audit = fixture
        .store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap();
    let sandbox_parent = crate::address::launched_parent(&audit.agents, &fixture.child)
        .unwrap()
        .clone();
    fixture.child.isolation = None;
    let mut notices = CaptureNotices::default();
    let prepared = prepare_child_resume(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        &sandbox_parent,
        Some(Sandbox),
        None,
        None,
        false,
        std::sync::Arc::new(crate::config::MachineConfig::default()),
        &fixture.ambient(),
        &mut notices,
    )
    .expect("sandbox parent clamps default host child without refusal");
    assert_eq!(prepared.capped_isolation, Some(Sandbox));
    assert_eq!(prepared.request.identity.params.isolation, Some(Sandbox));
    assert!(
        notices.0.iter().any(|line| {
            line.contains("runs sandbox: machine policy asks for host isolation")
                && !line.contains("a subagent never runs looser than its parent")
        }),
        "expected sandbox clamp notice, got: {:?}",
        notices.0
    );
}

#[test]
fn reopen_child_refuses_when_parent_ended_or_has_no_pane() {
    let fixture = ReopenFixture::new(
        Some(crate::agents::PermissionMode::Auto),
        Some(crate::config::Isolation::Host),
    );
    let backend = crate::launcher::test_backend::Backend::default();
    fixture
        .store
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.workspace.workspace_id.clone(),
            "room",
            "claude",
            "SessionEnd",
            &crate::agents::AgentLifecycleObservation::new(
                Some("parent-1".into()),
                crate::agents::LifecycleSignal::Ended,
            ),
        ))
        .unwrap();
    let err = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        false,
        None,
        crate::config::MachineConfig::default(),
        &fixture.ambient(),
        &backend,
        std::time::Duration::from_millis(50),
        &mut crate::launcher::Unattended,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("parent @parent has ended"),
        "expected ended parent refusal, got: {err}"
    );
    assert!(!err.contains("rimz subagents"), "{err}");

    let fixture = ReopenFixture::new(
        Some(crate::agents::PermissionMode::Auto),
        Some(crate::config::Isolation::Host),
    );
    let mut orphan = fixture.child.clone();
    orphan.parent_agent_id = Some("missing-parent".into());
    let err = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &orphan,
        false,
        None,
        crate::config::MachineConfig::default(),
        &fixture.ambient(),
        &backend,
        std::time::Duration::from_millis(50),
        &mut crate::launcher::Unattended,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("parent"),
        "expected missing parent refusal, got: {err}"
    );
    assert!(!err.contains("rimz subagents"), "{err}");

    // Live parent that was never bound to a pane (`parent.pane == None`).
    let fixture = ReopenFixture::new(
        Some(crate::agents::PermissionMode::Auto),
        Some(crate::config::Isolation::Host),
    );
    let mut unbound_obs = crate::agents::AgentLifecycleObservation::new(
        Some("parent-unbound".into()),
        crate::agents::LifecycleSignal::Registered,
    );
    unbound_obs.agent_name = Some("unbound-parent".to_owned());
    unbound_obs.worktree_path = Some(fixture.cwd.display().to_string());
    fixture
        .store
        .append_event(&crate::EventEnvelope::agent_lifecycle(
            fixture.workspace.workspace_id.clone(),
            "room",
            "claude",
            "SessionStart",
            &unbound_obs,
        ))
        .unwrap();
    let mut unbound_child = fixture.child.clone();
    unbound_child.parent_agent_id = Some("parent-unbound".into());
    let backend = crate::launcher::test_backend::Backend {
        listed: Some(Vec::new()),
        split_ok: true,
        ..Default::default()
    };
    let err = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &unbound_child,
        false,
        None,
        crate::config::MachineConfig::default(),
        &fixture.ambient(),
        &backend,
        std::time::Duration::from_millis(50),
        &mut crate::launcher::Unattended,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("parent @unbound-parent has no") && err.contains("pane"),
        "expected unbound parent refusal, got: {err}"
    );
    assert!(!err.contains("rimz subagents"), "{err}");
    assert!(backend.splits.lock().unwrap().is_empty());
    assert!(backend.tabs.lock().unwrap().is_empty());

    // Live parent whose stored pane is no longer listed by the mux.
    let fixture = ReopenFixture::new(
        Some(crate::agents::PermissionMode::Auto),
        Some(crate::config::Isolation::Host),
    );
    let backend = crate::launcher::test_backend::Backend {
        listed: Some(Vec::new()),
        split_ok: true,
        ..Default::default()
    };
    let err = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        false,
        None,
        crate::config::MachineConfig::default(),
        &fixture.ambient(),
        &backend,
        std::time::Duration::from_millis(50),
        &mut crate::launcher::Unattended,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("parent @parent has no") && err.contains("pane"),
        "expected unlisted parent pane refusal, got: {err}"
    );
    assert!(!err.contains("rimz subagents"), "{err}");
    assert!(
        backend.splits.lock().unwrap().is_empty() && backend.tabs.lock().unwrap().is_empty(),
        "must not open a pane or companion tab when the parent's pane is gone"
    );
}

#[test]
fn reopen_child_refuses_when_bind_does_not_land_within_ceiling() {
    let fixture = ReopenFixture::new(
        Some(crate::agents::PermissionMode::Auto),
        Some(crate::config::Isolation::Host),
    );
    let backend = crate::launcher::test_backend::Backend {
        listed: Some(vec![fixture.live_parent_pane()]),
        split_ok: true,
        ..Default::default()
    };
    let err = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        false,
        None,
        crate::config::MachineConfig::default(),
        &fixture.ambient(),
        &backend,
        std::time::Duration::from_millis(20),
        &mut crate::launcher::Unattended,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("did not bind"),
        "expected bind ceiling refusal, got: {err}"
    );
    assert_eq!(backend.splits.lock().unwrap().len(), 1);
}

#[test]
fn concurrent_reopens_yield_one_pane_and_second_returns_already_bound() {
    let fixture = std::sync::Arc::new(ReopenFixture::new(
        Some(crate::agents::PermissionMode::Auto),
        Some(crate::config::Isolation::Host),
    ));
    let f_hook = std::sync::Arc::clone(&fixture);
    let backend = std::sync::Arc::new(crate::launcher::test_backend::Backend {
        listed: Some(vec![fixture.live_parent_pane()]),
        split_ok: true,
        on_open: Some(Box::new(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            f_hook.bind_child_in_store();
        })),
        ..Default::default()
    });
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let f = std::sync::Arc::clone(&fixture);
        let b = std::sync::Arc::clone(&backend);
        let bar = std::sync::Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            bar.wait();
            reopen_child_with(
                &f.workspace,
                &f.store,
                &f.child,
                false,
                None,
                crate::config::MachineConfig::default(),
                &f.ambient(),
                b.as_ref(),
                std::time::Duration::from_millis(500),
                &mut crate::launcher::Unattended,
            )
            .unwrap()
        }));
    }
    let mut outcomes: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    outcomes.sort_by_key(|o| matches!(o, ReopenChildOutcome::AlreadyBound));
    assert_eq!(
        outcomes,
        vec![
            ReopenChildOutcome::Reopened,
            ReopenChildOutcome::AlreadyBound
        ]
    );
    assert_eq!(
        backend.splits.lock().unwrap().len(),
        1,
        "two concurrent reopens must open only one pane"
    );
}

#[test]
fn reopen_child_succeeds_when_parent_is_hibernated_booked_to_stop_or_mid_turn() {
    for case in ["hibernated", "booked", "running"] {
        let fixture = ReopenFixture::new(
            Some(crate::agents::PermissionMode::Auto),
            Some(crate::config::Isolation::Host),
        );
        match case {
            "hibernated" => {
                crate::store::hibernate::record(
                    fixture.store.paths(),
                    crate::store::hibernate::Entry {
                        kind: crate::ids::AgentKind::new_unchecked("claude"),
                        agent_id: "parent-1".into(),
                        pane_id: fixture.parent_pane.clone(),
                        scope: fixture.cwd.clone(),
                        provider_pid: 999_991,
                        frozen_at: Timestamp::now(),
                        reclaimed_bytes: 0,
                        anon_at_freeze: 0,
                        step: 1,
                        wake_error: None,
                        stage: crate::store::hibernate::Stage::Swap,
                        unloaded_at: None,
                        wrapper_pid: None,
                        wrapper_start: None,
                    },
                )
                .unwrap();
            }
            "booked" => {
                crate::store::idle_stop::arm(
                    fixture.store.paths(),
                    crate::store::idle_stop::IdleStopRequest {
                        kind: crate::ids::AgentKind::new_unchecked("claude"),
                        agent_id: "parent-1".into(),
                        stop: crate::agents::IdleStop {
                            after_secs: 600,
                            requested_at: Timestamp::now(),
                            requested_by: None,
                        },
                    },
                )
                .unwrap();
            }
            "running" => {
                fixture
                    .store
                    .append_event(&crate::EventEnvelope::agent_lifecycle(
                        fixture.workspace.workspace_id.clone(),
                        "room",
                        "claude",
                        "UserPromptSubmit",
                        &crate::agents::AgentLifecycleObservation::new(
                            Some("parent-1".into()),
                            crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
                        ),
                    ))
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let store_clone = Store::open(
            fixture.store.paths().clone(),
            fixture.store.runtime_paths().clone(),
        )
        .unwrap();
        let workspace_id = fixture.workspace.workspace_id.clone();
        let child_kind = fixture.child.kind.clone();
        let child_id = fixture.child.agent_id.clone();
        let launch_id = fixture.child.launch_id.clone().unwrap();
        let backend = crate::launcher::test_backend::Backend {
            listed: Some(vec![fixture.live_parent_pane()]),
            split_ok: true,
            on_open: Some(Box::new(move || {
                store_clone
                    .attach_agent_pane(
                        &child_kind,
                        &child_id,
                        Some(&launch_id),
                        &crate::ids::LoginName::default(),
                        "room",
                        &crate::ids::PaneId::parse("tmux:%2").unwrap(),
                        crate::pane::RuntimeOwner::new(
                            crate::pane::RuntimeOwnerKind::Agent,
                            "otter",
                            999_992,
                            None,
                        ),
                        None,
                        None,
                        None,
                    )
                    .unwrap();
                let mut resumed = crate::agents::AgentLifecycleObservation::new(
                    Some(child_id.clone()),
                    crate::agents::LifecycleSignal::Registered,
                );
                resumed.launch_id = Some(launch_id.clone());
                store_clone
                    .append_event(&crate::EventEnvelope::agent_lifecycle(
                        workspace_id.clone(),
                        "room",
                        child_kind.as_str(),
                        "rimz.agent-resumed",
                        &resumed,
                    ))
                    .unwrap();
            })),
            ..Default::default()
        };
        let outcome = reopen_child_with(
            &fixture.workspace,
            &fixture.store,
            &fixture.child,
            false,
            None,
            crate::config::MachineConfig::default(),
            &fixture.ambient(),
            &backend,
            std::time::Duration::from_millis(200),
            &mut crate::launcher::Unattended,
        )
        .unwrap_or_else(|err| panic!("parent case {case} must allow reopen: {err:#}"));
        assert_eq!(outcome, ReopenChildOutcome::Reopened, "case {case}");
    }
}

#[test]
fn resume_resolved_refuses_ended_child_with_failed_project_profile_detail() {
    const ENV: &str = "RIMZ_TEST_CHILD_RESUME_FAILED_PROJECT_ROW";
    if std::env::var_os(ENV).is_none() {
        let home = tempfile::tempdir().unwrap();
        let rimz_dir = home.path().join(".rimz");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "launcher::child_resume::tests::resume_resolved_refuses_ended_child_with_failed_project_profile_detail",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_dir)
            .env(ENV, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return;
    }

    let home = crate::disk::paths::rimz_home();
    std::fs::create_dir_all(home.join("agents")).unwrap();
    std::fs::write(
        home.join("agents/claude.md"),
        "---\ndescription: Claude base\n---\nClaude house prompt.\n",
    )
    .unwrap();

    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(project.path().join(".rimz/subagents")).unwrap();
    std::fs::write(
        project.path().join(".rimz/subagents/broken.md"),
        "---\nharness: claude\n---\n",
    )
    .unwrap();
    std::fs::write(
        project.path().join(".rimz/subagents/worker.md"),
        "---\ndescription: Worker\nextends: broken\n---\n",
    )
    .unwrap();
    crate::trust::grant_with_roots(project.path(), &home).unwrap();

    let workspace = crate::WorkspaceResolver::resolve_under(project.path(), None, &home).unwrap();
    let store = Store::open(
        crate::StatePaths::under(workspace.workspace_id.clone(), &home.join("state")).unwrap(),
        crate::RuntimePaths::under(workspace.workspace_id.clone(), &home.join("runtime")).unwrap(),
    )
    .unwrap();
    let caller = AgentState::stub("claude", "parent", crate::agents::AgentStatus::Running);
    let mut child = AgentState::stub("claude", "child", crate::agents::AgentStatus::Success);
    child.name = Some("otter".to_owned());
    child.parent_agent_id = Some(caller.agent_id.clone());
    child.parent_agent_kind = Some(caller.kind.clone());
    child.launch_depth = Some(1);
    child.ended_at = Some(Timestamp::now());
    child.profile_scope = Some(ProfileScope::Subagents);

    let request = || DispatchRequest {
        target: "@otter".into(),
        text: "continue".into(),
        target_scope: None,
        current_channel: crate::address::AddressContext {
            channel: None,
            origin: crate::address::ChannelOrigin::Stamped,
        },
        caller: None,
        sender: crate::store::message::MessageSender::Human,
        automated: false,
        allow_fanout: false,
        mux: None,
        force: false,
        auto_compact: None,
        mode: crate::message::dispatch::DispatchMode::Steer,
        resuming_recipient: None,
        reply_wanted: false,
        premises: crate::store::message::Premise::NONE,
        about_run: None,
        selected: Vec::new(),
    };
    let mut interaction = crate::launcher::Unattended;

    let broken_prefix = format!(
        "{}: ",
        project.path().join(".rimz/subagents/broken.md").display()
    );
    let worker_prefix = format!(
        "{}: ",
        project.path().join(".rimz/subagents/worker.md").display()
    );
    let mut refuse = |profile: &str| {
        child.profile = Some(profile.into());
        let err = resume_resolved(
            &workspace,
            &store,
            &child,
            &caller,
            request(),
            &mut interaction,
        )
        .err()
        .expect("ended child with failing repo subagent must be refused");
        match err.downcast_ref::<crate::config::effective::EffectiveConfigErr>() {
            Some(crate::config::effective::EffectiveConfigErr::FailedDefinition(detail)) => {
                detail.clone()
            }
            _ => panic!("expected FailedDefinition from block_failed_launch, got: {err}"),
        }
    };

    let direct_detail = refuse("~broken");
    assert!(
        direct_detail.starts_with(&broken_prefix) && direct_detail.contains("description"),
        "expected direct failed-definition detail, got: {direct_detail}"
    );

    let chained_detail = refuse("~worker");
    assert!(
        chained_detail.starts_with(&worker_prefix)
            && chained_detail.contains("caused by:")
            && chained_detail.contains(&broken_prefix)
            && chained_detail.contains("description"),
        "expected caused-by failed-definition detail, got: {chained_detail}"
    );
}

#[test]
fn reopen_child_with_explicit_account_moves_within_pool_and_refuses_cross_pool() {
    let fixture = ReopenFixture::new(
        Some(crate::agents::PermissionMode::Auto),
        Some(crate::config::Isolation::Host),
    );
    fixture.store.record_workspace(&fixture.workspace).unwrap();
    let claude = crate::ids::AgentKind::new_unchecked("claude");
    let room_broken: crate::ids::LoginName = "room-broken".parse().unwrap();
    fixture
        .store
        .switch_room_login(&fixture.workspace, &claude, &room_broken)
        .unwrap();

    let work_home = fixture.home.join("claude-work");
    let apart_home = fixture.home.join("claude-apart");
    for home in [&work_home, &apart_home] {
        std::fs::create_dir_all(home).unwrap();
        let mut env = fixture.ambient();
        env.insert("CLAUDE_CONFIG_DIR".to_owned(), home.display().to_string());
        crate::agents::find_definition("claude")
            .unwrap()
            .managed_integration()
            .unwrap()
            .install(&env, Default::default())
            .unwrap();
    }
    let accounts_toml = format!(
        "[accounts.claude.work]\nhome = \"{}\"\n\
         [accounts.claude.apart]\nhome = \"{}\"\nhistory = \"standalone\"\n",
        work_home.display(),
        apart_home.display(),
    );
    let rimz_home = crate::disk::paths::rimz_home();
    std::fs::create_dir_all(&rimz_home).unwrap();
    std::fs::write(rimz_home.join("config.toml"), &accounts_toml).unwrap();
    let machine_config = crate::config::MachineConfig::parse_text(
        &rimz_home.join("config.toml"),
        &accounts_toml,
        &rimz_home,
    )
    .unwrap();
    let work: crate::ids::LoginName = "work".parse().unwrap();
    let apart: crate::ids::LoginName = "apart".parse().unwrap();

    // Cross-pool standalone target refuses before splitting any pane.
    let refuse_backend = crate::launcher::test_backend::Backend {
        listed: Some(vec![fixture.live_parent_pane()]),
        split_ok: true,
        ..Default::default()
    };
    let err = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        false,
        Some(&apart),
        machine_config.clone(),
        &fixture.ambient(),
        &refuse_backend,
        std::time::Duration::from_millis(50),
        &mut crate::launcher::Unattended,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("keeps its history apart") && err.contains("apart"),
        "expected cross-pool LoginMismatch refusal, got: {err}"
    );
    assert!(refuse_backend.splits.lock().unwrap().is_empty());

    // Same-pool shared target reopens on `work` without reading or writing the room selection.
    let store_clone = Store::open(
        fixture.store.paths().clone(),
        fixture.store.runtime_paths().clone(),
    )
    .unwrap();
    let workspace_id = fixture.workspace.workspace_id.clone();
    let child_kind = fixture.child.kind.clone();
    let child_id = fixture.child.agent_id.clone();
    let launch_id = fixture.child.launch_id.clone().unwrap();
    let work_bind = work.clone();
    let backend = crate::launcher::test_backend::Backend {
        listed: Some(vec![fixture.live_parent_pane()]),
        split_ok: true,
        on_open: Some(Box::new(move || {
            store_clone
                .attach_agent_pane(
                    &child_kind,
                    &child_id,
                    Some(&launch_id),
                    &work_bind,
                    "room",
                    &crate::ids::PaneId::parse("tmux:%2").unwrap(),
                    crate::pane::RuntimeOwner::new(
                        crate::pane::RuntimeOwnerKind::Agent,
                        "otter",
                        999_992,
                        None,
                    ),
                    None,
                    None,
                    None,
                )
                .unwrap();
            let mut resumed = crate::agents::AgentLifecycleObservation::new(
                Some(child_id.clone()),
                crate::agents::LifecycleSignal::Registered,
            );
            resumed.launch_id = Some(launch_id.clone());
            store_clone
                .append_event(&crate::EventEnvelope::agent_lifecycle(
                    workspace_id.clone(),
                    "room",
                    child_kind.as_str(),
                    "rimz.agent-resumed",
                    &resumed,
                ))
                .unwrap();
        })),
        ..Default::default()
    };

    let outcome = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        false,
        Some(&work),
        machine_config,
        &fixture.ambient(),
        &backend,
        std::time::Duration::from_millis(200),
        &mut crate::launcher::Unattended,
    )
    .unwrap();
    assert_eq!(outcome, ReopenChildOutcome::Reopened);
    let splits = backend.splits.lock().unwrap();
    assert_eq!(splits.len(), 1);
    let command = splits[0].command.as_deref().expect("split command");
    let payload_path = command
        .windows(2)
        .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
        .expect("exec request path in split argv");
    let payload = std::fs::read_to_string(payload_path).unwrap();
    let request = crate::harness::launch::decode_exec_request(&command[3], None, &payload).unwrap();
    assert_eq!(request.identity.params.login.as_ref(), Some(&work));
    let pins = crate::workspace::record::read(&fixture.store.paths().workspace_record)
        .unwrap()
        .pins;
    assert_eq!(pins.get(&claude), Some(&room_broken));
}

#[test]
fn child_resume_hook_trust_fix_names_resume_handle() {
    let mut fixture = ReopenFixture::new(
        Some(crate::agents::PermissionMode::Auto),
        Some(crate::config::Isolation::Host),
    );
    let codex_home = fixture.home.join(".codex");
    let mut ambient = fixture.ambient();
    ambient.insert("CODEX_HOME".to_owned(), codex_home.display().to_string());
    crate::agents::find_definition("codex")
        .unwrap()
        .managed_integration()
        .unwrap()
        .install(&ambient, Default::default())
        .unwrap();
    let config = codex_home.join("config.toml");
    let mut table: toml::Table = std::fs::read_to_string(&config).unwrap().parse().unwrap();
    table
        .get_mut("hooks")
        .unwrap()
        .as_table_mut()
        .unwrap()
        .remove("state");
    std::fs::write(&config, toml::to_string(&table).unwrap()).unwrap();
    fixture.child.kind = crate::ids::AgentKind::new_unchecked("codex");
    let backend = crate::launcher::test_backend::Backend {
        listed: Some(vec![fixture.live_parent_pane()]),
        split_ok: true,
        ..Default::default()
    };
    let err = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        true,
        None,
        crate::config::MachineConfig::default(),
        &ambient,
        &backend,
        std::time::Duration::from_millis(50),
        &mut crate::launcher::Unattended,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("`rimz agents resume @otter`"),
        "expected child hook-trust fix to reopen @otter on its own account, got: {err}"
    );
}

#[test]
fn child_resume_folder_trust_fix_names_the_childs_account() {
    let mut fixture = ReopenFixture::new(
        Some(crate::agents::PermissionMode::Auto),
        Some(crate::config::Isolation::Host),
    );
    let home = fixture.home.join("claude-work");
    std::fs::create_dir_all(&home).unwrap();
    let mut login_env = fixture.ambient();
    login_env.insert("CLAUDE_CONFIG_DIR".to_owned(), home.display().to_string());
    crate::agents::find_definition("claude")
        .unwrap()
        .managed_integration()
        .unwrap()
        .install(&login_env, Default::default())
        .unwrap();
    let rimz_home = crate::disk::paths::rimz_home();
    let machine_config = crate::config::MachineConfig::parse_text(
        &rimz_home.join("config.toml"),
        &format!("[accounts.claude.work]\nhome = \"{}\"\n", home.display()),
        &rimz_home,
    )
    .unwrap();
    fixture.child.login = Some("work".parse().unwrap());
    let audit = fixture
        .store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap();
    let parent = crate::address::launched_parent(&audit.agents, &fixture.child).unwrap();
    let err = prepare_child_resume(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        parent,
        Some(crate::config::Isolation::Host),
        Some(Unattended::Subagent),
        None,
        false,
        std::sync::Arc::new(machine_config),
        &fixture.ambient(),
        &mut crate::launcher::Unattended,
    )
    .err()
    .expect("an undecided folder must refuse");
    assert_eq!(
        format!("{err:#}"),
        format!(
            "supervised resume refused: claude account `work` has no trust decision and would stop at its trust prompt for `{}`: answer claude's folder-trust prompt there once on account `work`: run `rimz agents claude --account work` there",
            fixture.cwd.display()
        )
    );
}

#[test]
fn child_reopen_offers_account_move_hint_on_health_refusal_and_message_followup_does_not() {
    let fixture = ReopenFixture::new(
        Some(crate::agents::PermissionMode::Auto),
        Some(crate::config::Isolation::Host),
    );
    // `work` (shared with `default`) and `apart` (standalone) both exist with missing hooks.
    let work_home = fixture.home.join("claude-work");
    let apart_home = fixture.home.join("claude-apart");
    std::fs::create_dir_all(&work_home).unwrap();
    std::fs::create_dir_all(&apart_home).unwrap();
    let accounts_toml = format!(
        "[accounts.claude.work]\nhome = \"{}\"\n\
         [accounts.claude.apart]\nhome = \"{}\"\nhistory = \"standalone\"\n",
        work_home.display(),
        apart_home.display(),
    );
    let rimz_home = crate::disk::paths::rimz_home();
    std::fs::create_dir_all(&rimz_home).unwrap();
    let machine_config = crate::config::MachineConfig::parse_text(
        &rimz_home.join("config.toml"),
        &accounts_toml,
        &rimz_home,
    )
    .unwrap();
    let backend = crate::launcher::test_backend::Backend {
        listed: Some(vec![fixture.live_parent_pane()]),
        split_ok: true,
        ..Default::default()
    };

    // Reopen (`rimz agents resume @otter`) on a broken shared account offers `--account <other>`.
    let mut shared_child = fixture.child.clone();
    shared_child.login = Some("work".parse().unwrap());
    let reopen_err = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &shared_child,
        false,
        None,
        machine_config.clone(),
        &fixture.ambient(),
        &backend,
        std::time::Duration::from_millis(50),
        &mut crate::launcher::Unattended,
    )
    .unwrap_err()
    .to_string();
    assert!(
        reopen_err.contains("pass `--account <other>` to run it on another account"),
        "reopen on shared account must offer --account <other>, got: {reopen_err}"
    );

    // Reopen on a broken standalone account cannot move and offers no `--account` hint.
    let mut standalone_child = fixture.child.clone();
    standalone_child.login = Some("apart".parse().unwrap());
    let standalone_err = reopen_child_with(
        &fixture.workspace,
        &fixture.store,
        &standalone_child,
        false,
        None,
        machine_config.clone(),
        &fixture.ambient(),
        &backend,
        std::time::Duration::from_millis(50),
        &mut crate::launcher::Unattended,
    )
    .unwrap_err()
    .to_string();
    assert!(
        !standalone_err.contains("--account"),
        "standalone child reopen must not offer --account, got: {standalone_err}"
    );

    // Message follow-up (`accepts_account = false`) takes no `--account` and offers none.
    let audit = fixture
        .store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap();
    let parent = crate::address::launched_parent(&audit.agents, &shared_child).unwrap();
    let followup_err = prepare_child_resume(
        &fixture.workspace,
        &fixture.store,
        &shared_child,
        parent,
        Some(crate::config::Isolation::Host),
        Some(Unattended::Subagent),
        None,
        false,
        std::sync::Arc::new(machine_config),
        &fixture.ambient(),
        &mut crate::launcher::Unattended,
    )
    .err()
    .expect("missing hooks must fail")
    .to_string();
    assert!(
        !followup_err.contains("--account"),
        "message follow-up must not offer --account, got: {followup_err}"
    );
}

#[test]
fn prepare_child_resume_enforces_auto_approve_ceiling_across_kinds() {
    use crate::agents::PermissionMode::{AutoApprove, Yolo};

    // Pi parent recorded AutoApprove reopening a Claude child: AutoApprove allowed, Yolo refused.
    let mut fixture = ReopenFixture::new(Some(AutoApprove), Some(crate::config::Isolation::Host));
    let audit = fixture
        .store
        .runtime_projection(crate::RuntimeScope::Audit)
        .unwrap();
    let mut pi_parent = crate::address::launched_parent(&audit.agents, &fixture.child)
        .unwrap()
        .clone();
    pi_parent.kind = crate::ids::AgentKind::new_unchecked("pi");
    pi_parent.mode = Some(AutoApprove);

    fixture.child.mode = Some(AutoApprove);
    let ok_claude = prepare_child_resume(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        &pi_parent,
        Some(crate::config::Isolation::Host),
        None,
        None,
        false,
        std::sync::Arc::new(crate::config::MachineConfig::default()),
        &fixture.ambient(),
        &mut crate::launcher::Unattended,
    )
    .expect("Pi AutoApprove parent must allow Claude AutoApprove child");
    assert_eq!(ok_claude.posture.launch.mode, Some(AutoApprove));
    assert_eq!(
        ok_claude.posture.launch.args,
        crate::agents::find_definition("claude")
            .unwrap()
            .spec()
            .launch
            .permission_args(crate::agents::PermissionMode::Auto)
    );

    fixture.child.mode = Some(Yolo);
    let err_claude_yolo = prepare_child_resume(
        &fixture.workspace,
        &fixture.store,
        &fixture.child,
        &pi_parent,
        Some(crate::config::Isolation::Host),
        None,
        None,
        false,
        std::sync::Arc::new(crate::config::MachineConfig::default()),
        &fixture.ambient(),
        &mut crate::launcher::Unattended,
    )
    .err()
    .expect("Pi AutoApprove parent must refuse Claude Yolo child")
    .to_string();
    assert!(
        err_claude_yolo.contains("exceeds parent mode auto-approve"),
        "expected parent ceiling refusal, got: {err_claude_yolo}"
    );

    // Claude parent recorded AutoApprove reopening a Kiro child: AutoApprove allowed with Yolo
    // argv, Yolo refused.
    let claude_parent = crate::address::launched_parent(&audit.agents, &fixture.child)
        .unwrap()
        .clone();
    let mut kiro_child = fixture.child.clone();
    kiro_child.kind = crate::ids::AgentKind::new_unchecked("kiro");
    let mut kiro_run = fixture.run.clone();
    kiro_run.run_id = crate::RunId::new();
    kiro_run.kind = kiro_child.kind.clone();
    crate::harness::run::create(fixture.store.paths(), &kiro_run).unwrap();
    crate::agents::find_definition("kiro")
        .unwrap()
        .managed_integration()
        .unwrap()
        .install(&fixture.ambient(), Default::default())
        .unwrap();

    kiro_child.mode = Some(AutoApprove);
    let ok_kiro = prepare_child_resume(
        &fixture.workspace,
        &fixture.store,
        &kiro_child,
        &claude_parent,
        Some(crate::config::Isolation::Host),
        None,
        None,
        false,
        std::sync::Arc::new(crate::config::MachineConfig::default()),
        &fixture.ambient(),
        &mut crate::launcher::Unattended,
    )
    .expect("Claude AutoApprove parent must allow Kiro AutoApprove child");
    assert_eq!(ok_kiro.posture.launch.mode, Some(AutoApprove));
    assert_eq!(ok_kiro.posture.launch.args, ["--trust-all-tools"]);

    kiro_child.mode = Some(Yolo);
    let err_kiro_yolo = prepare_child_resume(
        &fixture.workspace,
        &fixture.store,
        &kiro_child,
        &claude_parent,
        Some(crate::config::Isolation::Host),
        None,
        None,
        false,
        std::sync::Arc::new(crate::config::MachineConfig::default()),
        &fixture.ambient(),
        &mut crate::launcher::Unattended,
    )
    .err()
    .expect("Claude AutoApprove parent must refuse Kiro Yolo child")
    .to_string();
    assert!(
        err_kiro_yolo.contains("exceeds parent mode auto-approve"),
        "expected parent ceiling refusal for kiro yolo, got: {err_kiro_yolo}"
    );
}
