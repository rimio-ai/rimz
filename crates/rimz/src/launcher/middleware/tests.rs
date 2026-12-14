use std::time::Duration;

use super::*;
use crate::agents::{LaunchParams, LaunchRecord, PermissionMode, TierStamp};
use crate::config::Isolation;
use crate::config::tiers::ModelTier;
use crate::harness::spec::Cell;
use crate::ids::{AgentKind, LoginName, WorkflowRunId};
use crate::launcher::seat_resolver::SeatReadiness;

#[test]
fn launch_origin_precedence_workflow_over_loop_over_agent_over_typed() {
    assert_eq!(
        LaunchOrigin::resolve(Starter::Human, false, false, false),
        LaunchOrigin::Typed
    );
    assert_eq!(
        LaunchOrigin::resolve(Starter::Human, false, false, true),
        LaunchOrigin::Agent
    );
    assert_eq!(
        LaunchOrigin::resolve(Starter::Agent, false, false, false),
        LaunchOrigin::Agent
    );
    assert_eq!(
        LaunchOrigin::resolve(Starter::Agent, false, true, true),
        LaunchOrigin::Loop
    );
    assert_eq!(
        LaunchOrigin::resolve(Starter::Human, true, true, true),
        LaunchOrigin::Workflow
    );
    assert_eq!(
        LaunchOrigin::resolve(Starter::Workflow, false, true, true),
        LaunchOrigin::Workflow
    );
}

#[test]
fn workflow_context_prefers_pin_and_falls_back_to_env() {
    let pin = crate::store::workflow_run::Pin {
        run: WorkflowRunId::parse("wf_0123456789abcdef0123456789abcdef").unwrap(),
        step: 4,
        attempt: 2,
    };
    assert_eq!(
        resolve_workflow_context_with_env(
            Some(&pin),
            Some("wf_other".to_owned()),
            Some("9.1".to_owned()),
        ),
        Some(WorkflowContext {
            run: "wf_0123456789abcdef0123456789abcdef".to_owned(),
            step: Some("4.2".to_owned()),
        })
    );
    assert_eq!(
        resolve_workflow_context_with_env(
            None,
            Some("wf_env".to_owned()),
            Some(" 9.1 ".to_owned()),
        ),
        Some(WorkflowContext {
            run: "wf_env".to_owned(),
            step: Some("9.1".to_owned()),
        })
    );
    assert_eq!(
        resolve_workflow_context_with_env(None, Some("wf_env".to_owned()), Some(String::new())),
        Some(WorkflowContext {
            run: "wf_env".to_owned(),
            step: None,
        })
    );
    assert_eq!(
        resolve_workflow_context_with_env(None, None, Some("9.1".to_owned())),
        None
    );
}

#[test]
fn build_plan_fields_covers_variant_used_tier_readiness_and_passes() {
    let rt = crate::agents::find_runtime("opencode-mini").unwrap();
    let Cell::Agent(mut cell) = Cell::agent(AgentKind::new_unchecked("opencode")) else {
        unreachable!("Cell::agent always returns Cell::Agent");
    };
    cell.variant = rt.variant;
    cell.launch = LaunchParams {
        model: Some("mini-model".to_owned()),
        mode: Some(PermissionMode::Auto),
        budget: Some("$5".to_owned()),
        tier: Some(Box::new(TierStamp {
            tier: ModelTier::Junior,
            model: "mini-model".to_owned(),
            used_tier: Some(ModelTier::Senior),
            skipped: Vec::new(),
            unbuildable: Vec::new(),
        })),
        record: Some(Box::new(LaunchRecord {
            model: Some("mini-model".to_owned()),
            effort: None,
            harness: None,
            agent: None,
            fast: None,
            code_mode: None,
            auto_compact: None,
            loop_section: None,
        })),
        ..Default::default()
    };
    cell.tier_passes = vec![
        TierWalkPass::Unavailable {
            model: "opus".to_owned(),
            reason: TierSkipReason::DailyCap {
                spend_usd: 10.into(),
                cap_usd: 10.into(),
                window: None,
            },
        },
        TierWalkPass::Unbuildable {
            model: "bad".to_owned(),
            error: "unknown model".to_owned(),
        },
    ];
    let login = crate::agents::session_login(
        &AgentKind::new_unchecked("opencode"),
        Some(&LoginName::default()),
        &crate::config::AccountsConfig::default(),
    )
    .unwrap();
    let checked_at = jiff::Timestamp::from_millisecond(1_700_000_000_000).unwrap();
    let seat = ResolvedSeat {
        cell,
        login,
        isolation: Isolation::Sandbox,
        readiness: SeatReadiness {
            status: SeatReadinessStatus::Unknown(AccountUnknownReason::StaleProbe),
            checked_at: Some(checked_at),
        },
        team_name: None,
        inferred_lane: None,
        qualified_spec: None,
        isolation_clamp: None,
        permission_clamp: None,
        yolo_sandbox: false,
        warnings: Vec::new(),
    };

    let fields = build_plan_fields(&seat);
    assert_eq!(fields.kind, "opencode");
    assert_eq!(fields.harness, "opencode-mini");
    assert_eq!(fields.model.as_deref(), Some("mini-model"));
    assert_eq!(fields.tier.as_deref(), Some("senior"));
    assert_eq!(fields.account, "default");
    assert_eq!(fields.mode.as_deref(), Some("auto"));
    assert_eq!(fields.isolation, "sandbox");
    assert_eq!(fields.budget.as_deref(), Some("$5"));
    assert_eq!(
        fields.readiness,
        PlanReadiness::Unknown(PlanUnknownReason::StaleProbe)
    );
    assert_eq!(
        fields.passes,
        vec![
            PlanPass {
                model: "opus".to_owned(),
                reason: PlanPassReason::Unavailable(PlanUnavailableReason::DailyCap),
            },
            PlanPass {
                model: "bad".to_owned(),
                reason: PlanPassReason::Unbuildable {
                    error: "unknown model".to_owned(),
                },
            },
        ]
    );
    assert_eq!(fields.read_at.as_deref(), Some("2023-11-14T22:13:20Z"));
}

#[test]
fn format_change_notice_names_seat_and_every_changed_field() {
    let before = SeatRequest::for_profile("claude");
    let plan = plan_fields_with_posture(Some("ask"), "sandbox");
    assert_eq!(
        format_change_notice("claude", &before, &before, None, &plan),
        None
    );

    let mut after = before.clone();
    after.harness = crate::agents::find_runtime("codex");
    after.model = Some("gpt-5.4".to_owned());
    after.mode = Some(PermissionMode::Ask);
    after.isolation = Some(Isolation::Sandbox);
    after.timeout = Some(Duration::from_secs(90));
    let line =
        format_change_notice("claude", &before, &after, None, &plan).expect("changed notice");
    assert_eq!(
        line,
        "rimz: middleware changed claude: harness unset -> codex, model unset -> gpt-5.4, mode unset -> ask, isolation unset -> sandbox, timeout unset -> 90s"
    );
}

#[test]
fn reject_hold_and_refusal_formatting_preserve_cause_chain() {
    let reject = RejectOutcome {
        stem: "gate".to_owned(),
        file: PathBuf::from("/mw/gate.js"),
        reason: "denied".to_owned(),
        fixes: vec!["fix one".to_owned(), "fix two".to_owned()],
        logs: Vec::new(),
    };
    let rejected = reject_error("claude", &reject);
    assert_eq!(
        rejected.to_string(),
        "middleware /mw/gate.js rejected claude: denied\nfix one\nfix two"
    );
    assert!(matches!(
        rejected.downcast_ref::<MiddlewareError>(),
        Some(MiddlewareError::Reject {
            file,
            seat,
            reason,
            fixes,
        }) if file == Path::new("/mw/gate.js")
            && seat == "claude"
            && reason == "denied"
            && fixes == &vec!["fix one".to_owned(), "fix two".to_owned()]
    ));
    assert!(is_launch_refusal_error(&rejected));

    let hold = HoldOutcome {
        stem: "gate".to_owned(),
        file: PathBuf::from("/mw/gate.js"),
        reason: "wait".to_owned(),
        key: "k".to_owned(),
        logs: Vec::new(),
    };
    assert_eq!(
        hold_reason("claude", &hold),
        "middleware /mw/gate.js held claude: wait"
    );
    let hold_err = anyhow::Error::new(MiddlewareError::Hold {
        reason: hold_reason("claude", &hold),
        key: hold.key.clone(),
    });
    assert_eq!(
        hold_err.to_string(),
        "middleware /mw/gate.js held claude: wait"
    );
    assert!(!is_launch_refusal_error(&hold_err));

    let timeout_err = anyhow::Error::new(MiddlewareError::HoldTimeout {
        waited: Duration::from_secs(2),
        hold: hold_reason("claude", &hold),
        key: hold.key.clone(),
    });
    assert_eq!(
        timeout_err.to_string(),
        "start held for 2s: middleware /mw/gate.js held claude: wait"
    );
    assert!(is_launch_refusal_error(&timeout_err));

    let chain_err = anyhow::Error::new(MiddlewareError::Chain(ChainError {
        stem: Some("gate".to_owned()),
        file: PathBuf::from("/mw/gate.js"),
        location: None,
        message: "boom".to_owned(),
    }));
    assert_eq!(chain_err.to_string(), "middleware /mw/gate.js: boom");
    assert!(is_launch_refusal_error(&chain_err));

    let core_err = anyhow::Error::new(crate::config::ConfigErr::UnreadableCore {
        path: PathBuf::from("/home/.rimz/config.toml"),
        action: "launch",
        message: "bad toml".to_owned(),
        show_strict_hint: true,
    })
    .context("outer context");
    assert!(is_launch_refusal_error(&core_err));

    for non_launch_action in ["create a worktree", "resolve this room's account"] {
        let non_launch_core = anyhow::Error::new(crate::config::ConfigErr::UnreadableCore {
            path: PathBuf::from("/home/.rimz/config.toml"),
            action: non_launch_action,
            message: "bad toml".to_owned(),
            show_strict_hint: true,
        })
        .context("outer context");
        assert!(
            !is_launch_refusal_error(&non_launch_core),
            "non-launch unreadable core ({non_launch_action}) must not map to exit 122"
        );
    }

    let harness_refusal = crate::config::HarnessRefusal::NoModelSupport {
        harness: crate::agents::find_runtime("droid").unwrap(),
    };
    let unchanged = refusal_error(anyhow::Error::from(harness_refusal.clone()), Vec::new());
    assert!(
        unchanged
            .downcast_ref::<crate::config::HarnessRefusal>()
            .is_some()
    );
    assert!(!unchanged.chain().any(|cause| cause.is::<MiddlewareError>()));
    assert!(!is_launch_refusal_error(&unchanged));

    let attributed = refusal_error(
        anyhow::Error::from(harness_refusal.clone()),
        vec![MiddlewareChange {
            stem: "pin".to_owned(),
            file: PathBuf::from("/mw/pin.js"),
            fields: vec![RequestField::Harness],
        }],
    );
    assert!(attributed.chain().any(|cause| {
        cause
            .downcast_ref::<MiddlewareError>()
            .is_some_and(MiddlewareError::is_refusal)
    }));
    assert!(is_launch_refusal_error(&attributed));
    assert!(
        attributed
            .chain()
            .any(|cause| cause.is::<crate::config::HarnessRefusal>())
    );
    let rendered = format!("{attributed:#}");
    assert_eq!(
        rendered,
        format!("after middleware /mw/pin.js changed harness: {harness_refusal}")
    );
}

#[test]
fn seat_ctx_builder_populates_seats_and_updates_plans() {
    let workflow = WorkflowContext {
        run: "wf_1".to_owned(),
        step: Some("2.1".to_owned()),
    };
    let caller = CallerContext {
        profile: Some("lead".to_owned()),
        kind: "claude".to_owned(),
        account: "work".to_owned(),
        mode: Some("auto".to_owned()),
        isolation: Some("scoped".to_owned()),
    };
    let input = LaunchCtxInput {
        origin: LaunchOrigin::Workflow,
        loop_task: Some("nightly".to_owned()),
        workflow: Some(workflow),
        caller: Some(caller),
        cwd: PathBuf::from("/repo/sub"),
        checkout: PathBuf::from("/repo"),
        worktree: Some("wt-1".to_owned()),
        now: jiff::Timestamp::from_millisecond(1_700_000_000_000).unwrap(),
    };
    let base = vec![
        SeatRequest::for_profile("duo.lead"),
        SeatRequest::for_profile("duo.worker"),
    ];
    let mut builder = SeatCtxBuilder::new(&input, Some("duo"), &base).unwrap();
    let ctx0 = builder.seat_ctx(0, Some("lead"), Some("do work"), None);
    assert_eq!(ctx0["origin"], "workflow");
    assert_eq!(ctx0["loop"]["task"], "nightly");
    assert_eq!(ctx0["workflow"]["run"], "wf_1");
    assert_eq!(ctx0["workflow"]["step"], "2.1");
    assert_eq!(ctx0["caller"]["account"], "work");
    assert_eq!(ctx0["launch"]["team"], "duo");
    assert_eq!(ctx0["launch"]["seats"][0]["request"]["profile"], "duo.lead");
    assert!(ctx0["launch"]["seats"][0]["plan"].is_null());
    assert_eq!(ctx0["seat"]["index"], 0);
    assert_eq!(ctx0["seat"]["role"], "lead");
    assert_eq!(ctx0["seat"]["prompt"], "do work");
    assert!(ctx0["seat"]["source"].is_null());
    assert_eq!(ctx0["now"], "2023-11-14T22:13:20Z");

    builder.record_plan(0, serde_json::json!({ "kind": "claude" }));
    let mut source_agent =
        crate::testkit::agent_state("claude", "sess-1", jiff::Timestamp::UNIX_EPOCH);
    source_agent.name = Some("bright-otter".to_owned());
    source_agent.name_explicit = true;
    source_agent.login = Some("work".parse().unwrap());
    source_agent.profile = Some("~worker".to_owned());
    let source_ctx = seat_source_context(&source_agent, std::slice::from_ref(&source_agent));
    let ctx1 = builder.seat_ctx(1, Some("worker"), None, Some(&source_ctx));
    assert_eq!(ctx1["launch"]["seats"][0]["plan"]["kind"], "claude");
    assert!(ctx1["launch"]["seats"][1]["plan"].is_null());
    assert_eq!(ctx1["seat"]["index"], 1);
    assert_eq!(ctx1["seat"]["role"], "worker");
    assert!(ctx1["seat"]["prompt"].is_null());
    assert_eq!(ctx1["seat"]["source"]["address"], "@bright-otter");
    assert_eq!(ctx1["seat"]["source"]["kind"], "claude");
    assert_eq!(ctx1["seat"]["source"]["account"], "work");
    assert_eq!(ctx1["seat"]["source"]["profile"], "worker");
}

#[test]
fn build_launch_ctx_input_skips_launch_paths_on_empty_chain() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::ResolvedWorkspace {
        workspace_id: crate::ids::WorkspaceId::from_project_root(dir.path()),
        project_root: dir.path().to_path_buf(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: dir.path().to_path_buf(),
        worktree_branch: None,
        session_name: "room".to_owned(),
        mux_hint: None,
    };
    let worktree_config = WorktreeConfig::default();
    let now = jiff::Timestamp::from_millisecond(1_700_000_000_000).unwrap();
    let make_params = |worktree_name: Option<&'static str>| LaunchCtxParams {
        starter: Starter::Human,
        workflow_pin: None,
        loop_task: Some("nightly"),
        fire_env: None,
        has_loop_fire: false,
        caller: None,
        paths: LaunchCtxPaths::Pending {
            cwd: None,
            workspace: &workspace,
            worktree_config: &worktree_config,
            worktree_name,
        },
        now,
    };

    let empty_result = build_launch_ctx_input(&Chain::empty(), make_params(Some("..")))
        .expect("empty chain must not invoke launch_paths");
    assert!(empty_result.is_none());

    std::fs::write(
        dir.path().join("pass.js"),
        "export default (req, ctx, next) => next(req);\n",
    )
    .unwrap();
    let chain = Chain::load(dir.path(), &["pass".to_owned()]).unwrap();
    assert!(
        build_launch_ctx_input(&chain, make_params(Some(".."))).is_err(),
        "non-empty chain must resolve launch_paths"
    );
    let built = build_launch_ctx_input(&chain, make_params(None))
        .expect("non-empty chain must build launch context")
        .expect("non-empty chain must yield LaunchCtxInput");
    assert_eq!(built.origin, LaunchOrigin::Loop);
    assert_eq!(built.loop_task.as_deref(), Some("nightly"));
    assert_eq!(built.cwd, dir.path());
    assert_eq!(built.checkout, dir.path());
    assert_eq!(built.worktree, None);
    assert_eq!(built.now, now);
}

fn plan_fields_with_posture(mode: Option<&str>, isolation: &str) -> PlanFields {
    PlanFields {
        kind: "claude".to_owned(),
        harness: "claude".to_owned(),
        model: None,
        tier: None,
        account: "default".to_owned(),
        mode: mode.map(str::to_owned),
        isolation: isolation.to_owned(),
        budget: None,
        readiness: PlanReadiness::Yes,
        passes: Vec::new(),
        read_at: None,
    }
}

#[test]
fn evaluate_seat_notice_names_posture_change_from_profile_switch() {
    let dir = tempfile::tempdir().unwrap();
    let write_mw = |stem: &str, body: &str| {
        std::fs::write(dir.path().join(format!("{stem}.js")), body).unwrap();
        Chain::load(dir.path(), &[stem.to_owned()]).unwrap()
    };
    let resolve = |req: &SeatRequest| -> std::result::Result<((), PlanFields), ResolveSeatError> {
        let fields = match req.profile.as_deref() {
            Some("fast_yolo") => plan_fields_with_posture(Some("yolo"), "host"),
            _ => plan_fields_with_posture(Some("ask"), "sandbox"),
        };
        Ok(((), fields))
    };
    let base = SeatRequest::for_profile("safe");
    let ctx = serde_json::json!({});

    let probe_then_switch = write_mw(
        "probe_then_switch",
        "export default (req, _ctx, next) => { next(req); return next({ ...req, profile: 'fast_yolo' }); };\n",
    );
    let SeatEvalOutcome::Accepted { change_notice, .. } =
        evaluate_seat(&probe_then_switch, "safe", &base, &ctx, resolve).unwrap()
    else {
        panic!("expected accepted outcome");
    };
    assert_eq!(
        change_notice.as_deref(),
        Some(
            "rimz: middleware changed safe: profile safe -> fast_yolo, mode ask -> yolo, isolation sandbox -> host"
        )
    );

    let direct_switch = write_mw(
        "direct_switch",
        "export default (req, _ctx, next) => next({ ...req, profile: 'fast_yolo' });\n",
    );
    let SeatEvalOutcome::Accepted { change_notice, .. } =
        evaluate_seat(&direct_switch, "safe", &base, &ctx, resolve).unwrap()
    else {
        panic!("expected accepted outcome");
    };
    assert_eq!(
        change_notice.as_deref(),
        Some("rimz: middleware changed safe: profile safe -> fast_yolo, mode yolo, isolation host")
    );

    let same_posture = write_mw(
        "same_posture",
        "export default (req, _ctx, next) => { next(req); return next({ ...req, profile: 'also_safe' }); };\n",
    );
    let SeatEvalOutcome::Accepted { change_notice, .. } =
        evaluate_seat(&same_posture, "safe", &base, &ctx, resolve).unwrap()
    else {
        panic!("expected accepted outcome");
    };
    assert_eq!(
        change_notice.as_deref(),
        Some("rimz: middleware changed safe: profile safe -> also_safe")
    );

    let budget_only = write_mw(
        "budget_only",
        "export default (req, _ctx, next) => next({ ...req, budget: '$5' });\n",
    );
    let SeatEvalOutcome::Accepted { change_notice, .. } =
        evaluate_seat(&budget_only, "safe", &base, &ctx, resolve).unwrap()
    else {
        panic!("expected accepted outcome");
    };
    assert_eq!(
        change_notice.as_deref(),
        Some("rimz: middleware changed safe: budget unset -> $5.00")
    );
}

#[test]
fn launch_paths_new_worktree_uses_launch_repo_root() {
    let dir = tempfile::tempdir().unwrap();
    let repo_a = dir.path().join("repo-a");
    let repo_b = dir.path().join("repo-b");
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();
    let workspace = crate::ResolvedWorkspace {
        workspace_id: crate::ids::WorkspaceId::from_project_root(&repo_a),
        project_root: repo_a,
        cwd_project_root: Some(repo_b.clone()),
        root_class: crate::workspace::RootClass::Repo,
        worktree_root: repo_b,
        worktree_branch: None,
        session_name: "room".to_owned(),
        mux_hint: None,
    };
    let cfg = WorktreeConfig::default();
    let expected =
        super::super::reconcile::cohort_worktree_path(&workspace, &cfg, "new-wt").unwrap();
    let (launch_cwd, checkout, wt) = launch_paths(None, &workspace, &cfg, Some("new-wt")).unwrap();
    assert_eq!(checkout, expected);
    assert_eq!(launch_cwd, expected);
    assert_eq!(wt.as_deref(), Some("new-wt"));
}
