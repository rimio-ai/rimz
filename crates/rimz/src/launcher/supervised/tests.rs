use super::*;
use crate as rimz;
use crate::agents::LaunchParams;
use crate::harness::plan::run_exit_policy;
use crate::{RuntimePaths, WorkspaceId};
#[test]
fn subagent_run_closes_its_pane_after_terminal_completion() {
    let dir = tempfile::tempdir().expect("temp dir");
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
        .expect("runtime");
    assert_eq!(run_exit_policy(true), (true, true));
    assert_eq!(run_exit_policy(false), (false, false));

    let run_id = rimz::RunId::new();
    let mut parent =
        crate::testkit::agent_state("claude", "parent-session", jiff::Timestamp::UNIX_EPOCH);
    parent.launch_id = Some("parent-launch".into());
    parent.name = Some("swift-otter".into());
    parent.team = Some("recon".into());
    parent.role = Some("planner".into());
    let launch = rimz::agents::LaunchParams {
        model: Some("gpt-5".to_owned()),
        profile: Some("reviewer".to_owned()),
        parent_agent_id: parent.launch_id.clone(),
        parent_agent_kind: Some(parent.kind.clone()),
        ..Default::default()
    };
    let launch_id = rimz::ids::AgentSessionId::from("child-id");
    let team_prompt = rimz::harness::team_prompt::TeamPrompt {
        consensus: rimz::harness::team_prompt::Consensus::BuiltIn,
        files: vec!["/team/pipeline.md".into()],
    };
    let system_prompt = rimz::config::PromptSource::File("/agents/child.md".into());
    let appended = [rimz::config::PromptSource::File("/agents/extra.md".into())];
    let skills = ["review".parse().unwrap()];
    let allowed_tools = ["Read".parse().unwrap()];
    let permission_args = ["--full-auto".to_owned()];
    let binding = rimz::agents::ProviderAccountBinding::decode(
        r#"{"scope":{"kind":"kind_wide"},"account_key":"acct"}"#,
    )
    .expect("provider binding");
    let worktree = Path::new("/tmp/child-worktree");
    let cell = rimz::harness::spec::AgentCell {
        notices: Vec::new(),
        empty_dir: None,
        timeout: None,
        resume_model_override: false,
        isolation_default: Some(rimz::config::Isolation::Scoped),
        kind: rimz::agents::definition_by_kind("codex")
            .unwrap()
            .spec()
            .kind_id(),
        args: permission_args.to_vec(),
        auto_compact: None,
        tuning: Default::default(),
        system_prompt_file: Some(system_prompt.clone()),
        append_system_prompt_files: appended.to_vec(),
        team_prompt: Some(team_prompt.clone()),
        machine_teams: false,
        leads_team: false,
        skills: Some(skills.to_vec()),
        seat_consensus_skill: false,
        mcps: None,
        no_skill_tool: false,
        rimz_capabilities: None,
        allowed_tools: Some(allowed_tools.to_vec()),
        tools: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
        tier_passes: Vec::new(),
        variant: None,
        seat_id: None,
        launch: LaunchParams::default(),
    };
    let mut cell = cell;
    cell.launch.clone_from(&launch);
    let layout = crate::harness::spec::LayoutSpec {
        columns: vec![crate::harness::spec::Column {
            rows: vec![crate::harness::spec::Cell::Agent(cell)],
            stacked: false,
        }],
    };
    let identities = [crate::store::writer::AgentLaunchIdentity {
        launch_id: None,
        kind: crate::ids::AgentKind::new_unchecked("codex"),
        agent_id: launch_id,
        name: "child".into(),
        name_explicit: true,
        launch: launch.clone(),
        run_id: Some(run_id.clone()),
        prompt: Some("work".into()),
    }];
    let managed = crate::agents::ManagedLaunchState::Bound(binding.clone());
    let mut panes = crate::harness::plan::compile_layout_panes(
        &layout,
        crate::harness::plan::LayoutPaneParams {
            runtime: &runtime,
            cwd: worktree,
            cleanup_worktree: true,
            in_place: false,
            pick_session: false,
            resume_seeds: None,
            launch_identities: &identities,
            agents: &[parent],
            reminder_section: None,
            leader_run: Some(crate::harness::plan::LayoutRunParams {
                result_file: None,
                run_id: &run_id,
                resume: None,
                leader_index: 0,
                managed_launch: Some(&managed),
                cleanup: true,
                subagent: true,
            }),
        },
    )
    .unwrap();
    let pane = panes.columns.remove(0).panes.remove(0);
    assert_eq!(
        pane.name.as_deref(),
        Some("recon · planner (@swift-otter) › reviewer subagent (@child)")
    );
    let payload = std::fs::read_to_string(pane.argv.last().expect("exec request file"))
        .expect("exec request contents");
    let request =
        rimz::harness::launch::decode_exec_request("codex", Some(worktree), &payload).unwrap();
    // Together `close_pane_on_exit`, `exit_on_run_completion`, `subagent` and
    // `team_prompt` select the wrapper's parent-receipt hold before it closes the pane.
    assert_eq!(
        request,
        rimz::harness::launch::ExecRequest {
            result_file: None,
            hibernate_wake: None,
            discarded_legacy_agent: None,
            degraded_to_bare: false,
            isolation_default: Some(rimz::config::Isolation::Scoped),
            kind: rimz::agents::definition_by_kind("codex")
                .unwrap()
                .spec()
                .kind_id(),
            action: rimz::harness::launch::ExecAction::Launch {
                prompt: Some("work".to_owned()),
                extra_args: permission_args.to_vec(),
            },
            system_prompt_file: Some(system_prompt),
            append_system_prompt_files: appended.to_vec(),
            team_prompt: Some(team_prompt),
            machine_teams: false,
            skills: Some(skills.to_vec()),
            seat_consensus_skill: false,
            mcps: None,
            no_skill_tool: false,
            rimz_capabilities: None,
            allowed_tools: Some(allowed_tools.to_vec()),
            tools: None,
            provider_account: rimz::harness::launch::ProviderAccountState::Pending { binding },
            run_id: Some(run_id),
            worktree_path: Some(worktree.to_path_buf()),
            close_pane_on_exit: true,
            exit_on_run_completion: true,
            subagent: true,
            continue_session: false,
            no_continue: false,
            follow_up_message: None,
            reminder_section: None,
            identity: rimz::harness::launch::ExecIdentity {
                row_key: None,
                resume_model_override: false,
                name: Some("child".to_owned()),
                name_explicit: true,
                launch_id: Some("child-id".to_owned()),
                params: launch,
            },
        }
    );
}

fn ladder_request(
    timeout: Option<Duration>,
    warn: Option<Vec<Duration>>,
    grace: Option<Duration>,
) -> SupervisedRunRequest {
    let mut seat = crate::harness::seat::SeatRequest::for_profile("worker");
    seat.timeout = timeout;
    let mut request = SupervisedRunRequest::new(
        seat,
        "Read the brief.".into(),
        crate::agents::ManagedLaunchState::PendingResolution,
    );
    request.subagent = true;
    request.warn = warn;
    request.grace = grace;
    request
}

fn minutes(values: &[u64]) -> Vec<Duration> {
    values.iter().map(|m| Duration::from_secs(m * 60)).collect()
}

fn ladder(
    request: &SupervisedRunRequest,
    definition: Option<u64>,
    defaults: &crate::config::SubagentsConfig,
) -> Result<DeadlineLadder> {
    resolve_deadline_ladder(
        request.seat.timeout,
        request.warn.as_deref(),
        request.grace,
        definition.map(|m| Duration::from_secs(m * 60)),
        defaults,
        jiff::Timestamp::UNIX_EPOCH,
    )
}

#[test]
fn deadline_ladder_takes_the_launch_then_the_definition_then_the_config() {
    let defaults = crate::config::SubagentsConfig::default();
    let unset = ladder_request(None, None, None);
    let explicit = ladder_request(Some(Duration::from_secs(20 * 60)), None, None);
    let timeouts = [(&unset, Some(90)), (&explicit, Some(90)), (&unset, None)]
        .map(|(request, definition)| ladder(request, definition, &defaults).unwrap().timeout);
    assert_eq!(timeouts.to_vec(), minutes(&[90, 20, 30]));
    assert_eq!(
        ladder(&unset, Some(90), &defaults).unwrap(),
        DeadlineLadder {
            timeout: Duration::from_secs(90 * 60),
            warn: minutes(&[10, 5]),
            grace: Duration::from_secs(5 * 60),
        }
    );
}

#[test]
fn deadline_ladder_filters_warnings_against_the_final_timeout() {
    let defaults = crate::config::SubagentsConfig::default();
    let unset = ladder_request(None, None, None);
    let warn = |request: &SupervisedRunRequest, definition| {
        ladder(request, definition, &defaults).unwrap().warn
    };
    assert_eq!(warn(&unset, Some(10)), minutes(&[5]));
    assert_eq!(warn(&unset, Some(4)), Vec::<Duration>::new());
    let given = ladder_request(
        Some(Duration::from_secs(5 * 60)),
        Some(
            [0, 300, 360, 180, 60, 180]
                .map(Duration::from_secs)
                .to_vec(),
        ),
        None,
    );
    assert_eq!(warn(&given, Some(90)), minutes(&[3, 1]));
    let disabled = ladder_request(None, Some(Vec::new()), Some(Duration::ZERO));
    assert_eq!(
        ladder(&disabled, Some(10), &defaults).unwrap(),
        DeadlineLadder {
            timeout: Duration::from_secs(10 * 60),
            warn: Vec::new(),
            grace: Duration::ZERO,
        }
    );
}

#[test]
fn deadline_ladder_refuses_a_malformed_config_or_an_overflow() {
    let unset = ladder_request(None, None, None);
    let config = |key: &str, value: &str| {
        let mut defaults = crate::config::SubagentsConfig::default();
        match key {
            "timeout" => defaults.timeout = value.into(),
            "warn" => defaults.warn = vec![value.into()],
            _ => defaults.grace = value.into(),
        }
        defaults
    };
    for key in ["timeout", "warn", "grace"] {
        let error = ladder(&unset, None, &config(key, "0")).unwrap_err();
        assert!(
            format!("{error:#}").contains(&format!("parsing agents.subagents.{key}")),
            "{error:#}"
        );
    }
    let error = resolve_deadline_ladder(
        unset.seat.timeout,
        unset.warn.as_deref(),
        unset.grace,
        Some(Duration::from_secs(90 * 60)),
        &crate::config::SubagentsConfig::default(),
        jiff::Timestamp::MAX,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "computing subagent kill deadline");
}

#[test]
fn supervised_preflight_admits_full_trio_plugin_and_refuses_without_trio() {
    let dir = tempfile::tempdir().expect("temp dir");
    let agents_d = dir.path().join("agents.d");
    for (kind, emits) in [
        ("triobot", "\"session_start\", \"turn_start\", \"turn_end\""),
        ("startbot", "\"session_start\", \"turn_start\""),
    ] {
        let bundle = agents_d.join(kind);
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(bundle.join("README.md"), "setup\n").unwrap();
        std::fs::write(
            bundle.join("agent.toml"),
            format!(
                "protocol = 1\nkind = \"{kind}\"\ndisplay-name = \"{kind}\"\nprocess-names = [\"{kind}\"]\nemits = [{emits}]\nsetup-doc = \"README.md\"\n"
            ),
        )
        .unwrap();
    }
    let loaded = crate::agents::plugins::load_from_root(&agents_d);
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let trio = loaded
        .definitions
        .iter()
        .copied()
        .find(|def| def.spec().kind == "triobot")
        .expect("triobot plugin");
    let start = loaded
        .definitions
        .iter()
        .copied()
        .find(|def| def.spec().kind == "startbot")
        .expect("startbot plugin");

    let cwd = dir.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let workspace = crate::ResolvedWorkspace {
        workspace_id: WorkspaceId::from_project_root(&cwd),
        project_root: cwd.clone(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: cwd.clone(),
        worktree_branch: None,
        session_name: "room".into(),
        mux_hint: None,
    };
    let launch = crate::worktree::resolve_launch_checkout(
        &workspace,
        &crate::config::WorktreeConfig::default(),
        None,
        Some(&cwd),
        crate::worktree::LaunchBase::Configured,
    )
    .expect("launch checkout");
    let trio_login =
        crate::agents::ProviderLogin::default_for(crate::ids::AgentKind::new_unchecked("triobot"));
    let start_login =
        crate::agents::ProviderLogin::default_for(crate::ids::AgentKind::new_unchecked("startbot"));

    preflight_agent(trio, &launch, &trio_login, "run from a project directory")
        .expect("full-trio plugin must pass supervised preflight");
    let trio_workflow = trust::workflow_problems(
        trust::TrustRecipe::Supervised,
        trio,
        &trio_login,
        Some((&cwd, None)),
        String::new,
    );
    assert!(
        trio_workflow.is_empty(),
        "full-trio plugin must pass workflow supervised preflight: {trio_workflow:?}"
    );

    let expected_reason = format!(
        "missing turn_end in emits: declare and emit it in {}",
        agents_d.join("startbot/agent.toml").display()
    );
    let err = preflight_agent(start, &launch, &start_login, "run from a project directory")
        .expect_err("plugin without turn_end must refuse supervised preflight");
    let text = err.to_string();
    assert!(
        text.contains("a verified executable turn-lifecycle signal is required")
            && text.contains(&expected_reason),
        "unexpected supervised refusal: {text}"
    );
    assert!(
        !text.contains("rimz hooks install"),
        "refusal must not suggest hooks install: {text}"
    );

    let start_workflow = trust::workflow_problems(
        trust::TrustRecipe::Supervised,
        start,
        &start_login,
        Some((&cwd, None)),
        String::new,
    );
    assert_eq!(start_workflow.len(), 1, "{start_workflow:?}");
    let workflow_refusal = trust::TrustRefusal(start_workflow);
    let workflow_text = workflow_refusal.detail();
    assert!(
        workflow_text.contains("a verified executable turn-lifecycle signal is required")
            && workflow_text.contains(&expected_reason),
        "unexpected workflow refusal: {workflow_text}"
    );
    assert!(
        !workflow_text.contains("rimz hooks install"),
        "workflow refusal must not suggest hooks install: {workflow_text}"
    );
}

#[test]
fn resolve_subagent_request_picks_admitted_tier_and_admission() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut launch = crate::config::effective::load_with_roots(
        &crate::config::MachineConfig::default(),
        dir.path(),
        dir.path(),
    )
    .expect("load launch agents");
    launch.profiles.0.insert(
        "~r".to_owned(),
        crate::config::Profile {
            agent: "codex".to_owned(),
            subagents: Some(vec!["scout".to_owned()]),
            ..Default::default()
        },
    );
    launch.profiles.0.insert(
        "~rplus".to_owned(),
        crate::config::Profile {
            agent: "codex".to_owned(),
            subagents: Some(vec!["scout".to_owned(), "~scout".to_owned()]),
            ..Default::default()
        },
    );
    for (key, agent) in [("scout", "codex"), ("~scout", "claude")] {
        launch.subagent_profiles.0.insert(
            key.to_owned(),
            crate::config::Profile {
                agent: agent.to_owned(),
                ..Default::default()
            },
        );
    }
    let commands = crate::config::CommandsConfig::default();

    let mut caller =
        crate::agents::AgentState::stub("codex", "parent", crate::agents::AgentStatus::Running);
    caller.profile = Some("~r".to_owned());
    let machine_pick =
        resolve_subagent_request("scout", Some(&caller), &launch, &commands).expect("machine tier");
    assert_eq!(machine_pick.spec.as_ref(), "scout");
    assert!(matches!(
        machine_pick.embedded,
        crate::harness::plan::EmbeddedAdmission::Machine
    ));

    caller.profile = Some("~rplus".to_owned());
    let repo_pick =
        resolve_subagent_request("scout", Some(&caller), &launch, &commands).expect("repo tier");
    assert_eq!(repo_pick.spec.as_ref(), "~scout");
    assert!(matches!(
        repo_pick.embedded,
        crate::harness::plan::EmbeddedAdmission::Any
    ));
}
