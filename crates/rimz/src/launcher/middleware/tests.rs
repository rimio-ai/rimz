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
        facts: Vec::new(),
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
        facts: Vec::new(),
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
    let state = crate::StatePaths::for_project_root_under(dir.path(), dir.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, dir.path());
    let machine = MachineConfig::default();
    let input = LaunchCtxInput {
        origin: LaunchOrigin::Workflow,
        loop_task: Some("nightly".to_owned()),
        workflow: Some(workflow),
        caller: Some(caller),
        cwd: PathBuf::from("/repo/sub"),
        checkout: PathBuf::from("/repo"),
        worktree: Some("wt-1".to_owned()),
        now: jiff::Timestamp::from_millisecond(1_700_000_000_000).unwrap(),
        fact_scope: LaunchFactScope {
            runtime: &runtime,
            state: &state,
            workspace: &workspace,
            machine: &machine,
        },
        fact_memo: Rc::new(RefCell::new(AttemptFactMemo::default())),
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
    let state = crate::StatePaths::for_project_root_under(dir.path(), dir.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, dir.path());
    let machine = MachineConfig::default();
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
        facts: LaunchFactScope {
            runtime: &runtime,
            state: &state,
            workspace: &workspace,
            machine: &machine,
        },
        fact_memo: None,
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
        evaluate_seat(&probe_then_switch, "safe", &base, &ctx, None, resolve).unwrap()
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
        evaluate_seat(&direct_switch, "safe", &base, &ctx, None, resolve).unwrap()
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
        evaluate_seat(&same_posture, "safe", &base, &ctx, None, resolve).unwrap()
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
        evaluate_seat(&budget_only, "safe", &base, &ctx, None, resolve).unwrap()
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

struct FakeMachineHost {
    cpu: Option<crate::proc::pressure::Pressure>,
    io: Option<crate::proc::pressure::Pressure>,
    memory_psi: Option<crate::proc::pressure::Pressure>,
    memory_available: Rc<std::cell::Cell<Option<u64>>>,
    disk_free: Option<u64>,
    calls: Rc<std::cell::Cell<usize>>,
}

impl MachineHost for FakeMachineHost {
    fn pressure(
        &self,
        resource: crate::proc::pressure::Resource,
    ) -> Option<crate::proc::pressure::Pressure> {
        match resource {
            crate::proc::pressure::Resource::Cpu => {
                self.calls.set(self.calls.get() + 1);
                self.cpu
            }
            crate::proc::pressure::Resource::Io => self.io,
            crate::proc::pressure::Resource::Memory => self.memory_psi,
        }
    }

    fn memory_available_bytes(&self) -> Option<u64> {
        self.memory_available.get()
    }

    fn disk_free_bytes(&self, _checkout: &Path) -> Option<u64> {
        self.disk_free
    }
}

fn dir_workspace(project_root: &Path) -> crate::ResolvedWorkspace {
    crate::ResolvedWorkspace {
        workspace_id: crate::ids::WorkspaceId::from_project_root(project_root),
        project_root: project_root.to_path_buf(),
        cwd_project_root: None,
        root_class: crate::workspace::RootClass::Directory,
        worktree_root: project_root.to_path_buf(),
        worktree_branch: None,
        session_name: "room".to_owned(),
        mux_hint: None,
    }
}

#[test]
fn ctx_machine_exposes_psi_memory_and_checkout_disk_without_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let project_root = dir.path().join("repo");
    let mw_dir = dir.path().join("mw");
    std::fs::create_dir_all(&project_root).unwrap();
    std::fs::create_dir_all(&mw_dir).unwrap();
    let workspace = dir_workspace(&project_root);
    let state = crate::StatePaths::for_project_root_under(&project_root, dir.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, dir.path());
    let machine = MachineConfig::default();
    let now = jiff::Timestamp::from_second(2_000_000_000).unwrap();

    std::fs::write(
        mw_dir.join("machine.js"),
        r#"
        export default function (req, ctx, next) {
            const m = ctx.machine;
            if (!Object.isFrozen(m) || !Object.isFrozen(m.pressure) || !Object.isFrozen(m.pressure.cpu)) {
                throw new Error("machine not frozen");
            }
            if (m.pressure.cpu.avg10 !== 22.92 || m.pressure.cpu.avg60 !== 0.1) {
                throw new Error("bad cpu pressure: " + JSON.stringify(m.pressure.cpu));
            }
            if (m.pressure.io !== null) {
                throw new Error("missing io pressure must read null");
            }
            if (m.pressure.memory !== null) {
                throw new Error("missing memory pressure must read null");
            }
            if (m.memory_available_bytes !== 4096) {
                throw new Error("bad memory_available_bytes: " + m.memory_available_bytes);
            }
            if (m.disk_free_bytes !== 8192) {
                throw new Error("bad disk_free_bytes: " + m.disk_free_bytes);
            }
            return next(req);
        }
        "#,
    )
    .unwrap();

    let chain = Chain::load(&mw_dir, &["machine".to_owned()]).unwrap();
    let base = SeatRequest::for_profile("claude");
    let calls = Rc::new(std::cell::Cell::new(0usize));
    let mut reader = LaunchFactReader::new(
        LaunchFactScope {
            runtime: &runtime,
            state: &state,
            workspace: &workspace,
            machine: &machine,
        },
        project_root.clone(),
        now,
        Rc::new(RefCell::new(AttemptFactMemo::default())),
    )
    .with_machine_host(FakeMachineHost {
        cpu: Some(crate::proc::pressure::Pressure {
            avg10: 22.92,
            avg60: 0.10,
        }),
        io: None,
        memory_psi: None,
        memory_available: Rc::new(std::cell::Cell::new(Some(4096))),
        disk_free: Some(8192),
        calls: Rc::clone(&calls),
    });

    let EvalOutcome::Plan(plan) = chain
        .evaluate(&base, &json!({}), &mut reader, |_| {
            Ok::<_, String>(ResolvedPlan {
                fields: plan_fields_with_posture(Some("ask"), "host"),
                handle: (),
            })
        })
        .unwrap()
    else {
        panic!("expected plan");
    };
    assert_eq!(calls.get(), 1);
    assert_eq!(plan.facts, vec![FactKey::Property("machine".to_owned())]);

    let missing_checkout = project_root.join("new-wt-not-created");
    assert_eq!(SystemMachineHost.disk_free_bytes(&missing_checkout), None);
    assert!(SystemMachineHost.disk_free_bytes(&project_root).is_some());
}

#[test]
fn ctx_reading_reads_every_when_key_enforces_no_git_and_uses_launch_config_and_clock() {
    use std::sync::atomic::Ordering::Relaxed;

    let dir = tempfile::tempdir().unwrap();
    let project_root = dir.path().join("repo");
    let merged_root = dir.path().join("merged");
    let branch_ci_root = dir.path().join("branch-ci");
    let config_home = dir.path().join("home");
    let claude_work_home = dir.path().join("claude-work");
    let mw_dir = dir.path().join("mw");
    for path in [
        project_root.join(".rimz/team"),
        merged_root.clone(),
        branch_ci_root.clone(),
        config_home.clone(),
        claude_work_home.clone(),
        mw_dir.clone(),
    ] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(
        crate::harness::scratch::board_path(&project_root),
        "Stage: Review (@reviewer)\n",
    )
    .unwrap();

    let workspace = dir_workspace(&project_root);
    let state = crate::StatePaths::for_project_root_under(&project_root, dir.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, dir.path());

    let toml = format!(
        "[accounts.claude.work]\nhome = {:?}\n[accounts.use]\nclaude = \"work\"\n",
        claude_work_home
    );
    let machine =
        MachineConfig::parse_text(&config_home.join("config.toml"), &toml, &config_home).unwrap();

    let now = jiff::Timestamp::from_second(2_000_000_000).unwrap();
    let pr_cache = json!({
        "path_repos": {
            project_root.to_string_lossy().to_string(): "org/repo",
            merged_root.to_string_lossy().to_string(): "org/repo",
            branch_ci_root.to_string_lossy().to_string(): "org/repo",
        },
        "repos": {
            "org/repo": { "ok": true, "refreshed_at_ms": 2_000_000_000_000u64 }
        },
        "states": {
            project_root.to_string_lossy().to_string(): {
                "state": "open",
                "number": 12,
                "ci": "passing",
                "ci_sha": "abc1234",
                "open": {
                    "head": "abc1234",
                    "auto_merge": true,
                    "mergeability": { "state": "mergeable", "head": "abc1234" },
                    "review": "approved",
                }
            },
            merged_root.to_string_lossy().to_string(): {
                "state": "merged",
                "number": 13,
                "ci": "passing",
            },
        },
        "branch_ci": {
            branch_ci_root.to_string_lossy().to_string(): "failing",
        },
        "branches": {
            "org/repo": {
                "main": {
                    "pr": { "state": "open", "number": 99, "ci": "passing" },
                    "ci": "passing"
                }
            }
        }
    });
    std::fs::create_dir_all(runtime.pr_state_path().parent().unwrap()).unwrap();
    std::fs::write(
        runtime.pr_state_path(),
        serde_json::to_string(&pr_cache).unwrap(),
    )
    .unwrap();

    let claude_work: crate::ids::LoginKey = "claude@work".parse().unwrap();
    let claude_default: crate::ids::LoginKey = "claude@default".parse().unwrap();
    let agy_default: crate::ids::LoginKey = "antigravity@default".parse().unwrap();
    let make_entry = |used_5h: u8, used_7d: Option<u8>| {
        let mut windows = vec![crate::agents::RateLimitWindow {
            duration_mins: Some(300),
            used_percentage: Some(used_5h),
            observed_at: Some(now - jiff::SignedDuration::from_mins(5)),
            resets_at: Some(now + jiff::SignedDuration::from_hours(1)),
            ..Default::default()
        }];
        if let Some(used) = used_7d {
            windows.push(crate::agents::RateLimitWindow {
                duration_mins: Some(10_080),
                used_percentage: Some(used),
                observed_at: Some(now - jiff::SignedDuration::from_mins(5)),
                resets_at: Some(now + jiff::SignedDuration::from_hours(24)),
                ..Default::default()
            });
        }
        crate::agents::RateLimitCacheEntry {
            limits: crate::agents::AgentRateLimits { windows },
            ..Default::default()
        }
    };
    crate::disk::atomic::write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(&runtime),
        &crate::agents::account::RateLimitsCache {
            entries: [
                (claude_work.into(), make_entry(80, Some(35))),
                (claude_default.into(), make_entry(10, None)),
                (agy_default.into(), make_entry(60, None)),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        },
    )
    .unwrap();

    std::fs::write(
        mw_dir.join("check_all.js"),
        r#"
        export default function (req, ctx, next) {
            const assertEq = (label, got, want) => {
                if (got !== want) throw new Error(`${label}: got ${JSON.stringify(got)}, want ${JSON.stringify(want)}`);
            };
            assertEq("team.stage", ctx.reading("team.stage"), "Review");
            assertEq("team.stage[feat]", ctx.reading("team.stage[feat]"), null);
            assertEq("ci", ctx.reading("ci"), null);
            assertEq("ci[main]", ctx.reading("ci[main]"), "passed");
            assertEq("ci [main]", ctx.reading("ci [main]"), "passed");
            assertEq("pr", ctx.reading("pr"), "open");
            assertEq("pr[main]", ctx.reading("pr[main]"), "open");
            assertEq("pr.queue", ctx.reading("pr.queue"), "armed");
            assertEq("pr.mergeable", ctx.reading("pr.mergeable"), "mergeable");
            assertEq("pr.review", ctx.reading("pr.review"), "approved");
            assertEq("window.5h.left no provider", ctx.reading("window.5h.left"), null);
            assertEq("window.5h.left claude room", ctx.reading("window.5h.left", { provider: "claude" }), "20");
            assertEq("window.5h.left claude default", ctx.reading("window.5h.left", { provider: "claude", account: "default" }), "90");
            assertEq("window.7d.left claude room", ctx.reading("window.7d.left", { provider: "claude" }), "65");
            assertEq("window.5h.left agy alias", ctx.reading("window.5h.left", { provider: "agy" }), "40");
            return next(req);
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("ci_only.js"),
        r#"
        export default function (req, ctx, next) {
            log(String(ctx.reading("ci")));
            return next(req);
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("later_window.js"),
        r#"
        export default function (req, ctx, next) {
            if (ctx.reading("window.5h.left", { provider: "claude" }) !== "100") {
                throw new Error("expected reset projection at later ctx.now");
            }
            return next(req);
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("bad_key.js"),
        "export default (req, ctx, next) => { try { ctx.reading('bogus'); } catch {} return next(req); };\n",
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("bad_provider.js"),
        "export default (req, ctx, next) => { ctx.reading('window.5h.left', { provider: 'nope' }); return next(req); };\n",
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("bad_account.js"),
        "export default (req, ctx, next) => { ctx.reading('window.5h.left', { provider: 'claude', account: 'bad/name' }); return next(req); };\n",
    )
    .unwrap();

    let scope = LaunchFactScope {
        runtime: &runtime,
        state: &state,
        workspace: &workspace,
        machine: &machine,
    };
    let base = SeatRequest::for_profile("claude");
    let ok_plan = |_: &SeatRequest| {
        Ok::<_, String>(ResolvedPlan {
            fields: plan_fields_with_posture(Some("ask"), "host"),
            handle: (),
        })
    };

    let loads_before = crate::testkit::WORK_COUNTERS
        .machine_config_loads
        .load(Relaxed);
    let spawns_before = crate::proc::testkit::spawn_count();

    let chain = Chain::load(&mw_dir, &["check_all".to_owned()]).unwrap();
    let mut reader = LaunchFactReader::new(
        scope,
        project_root.clone(),
        now,
        Rc::new(RefCell::new(AttemptFactMemo::default())),
    );
    let EvalOutcome::Plan(plan) = chain
        .evaluate(&base, &json!({}), &mut reader, ok_plan)
        .unwrap()
    else {
        panic!("expected plan");
    };
    assert_eq!(plan.facts.len(), 14);
    assert!(plan.facts.contains(&FactKey::Reading {
        key: "ci[main]".to_owned(),
        provider: None,
        account: None,
    }));
    assert!(!plan.facts.contains(&FactKey::Reading {
        key: "ci [main]".to_owned(),
        provider: None,
        account: None,
    }));
    assert_eq!(
        crate::testkit::WORK_COUNTERS
            .machine_config_loads
            .load(Relaxed)
            - loads_before,
        0,
        "ctx.reading must not call MachineConfig::load_lenient()"
    );
    assert_eq!(
        crate::proc::testkit::spawn_count() - spawns_before,
        0,
        "ctx.reading must not spawn processes"
    );

    let ci_chain = Chain::load(&mw_dir, &["ci_only".to_owned()]).unwrap();
    for (checkout, expected) in [(&merged_root, "passed"), (&branch_ci_root, "failed")] {
        let mut reader = LaunchFactReader::new(
            scope,
            checkout.clone(),
            now,
            Rc::new(RefCell::new(AttemptFactMemo::default())),
        );
        let EvalOutcome::Plan(plan) = ci_chain
            .evaluate(&base, &json!({}), &mut reader, ok_plan)
            .unwrap()
        else {
            panic!("expected plan");
        };
        assert_eq!(plan.logs[0].message, expected);
    }

    let later = now + jiff::SignedDuration::from_hours(2);
    let later_chain = Chain::load(&mw_dir, &["later_window".to_owned()]).unwrap();
    let mut later_reader = LaunchFactReader::new(
        scope,
        project_root.clone(),
        later,
        Rc::new(RefCell::new(AttemptFactMemo::default())),
    );
    assert!(matches!(
        later_chain
            .evaluate(&base, &json!({}), &mut later_reader, ok_plan)
            .unwrap(),
        EvalOutcome::Plan(_)
    ));

    for (stem, expected_substr) in [
        ("bad_key", "invalid reading key `bogus`"),
        ("bad_provider", "unknown provider `nope`"),
        ("bad_account", "invalid account `bad/name`"),
    ] {
        let bad_chain = Chain::load(&mw_dir, &[stem.to_owned()]).unwrap();
        let mut bad_reader = LaunchFactReader::new(
            scope,
            project_root.clone(),
            now,
            Rc::new(RefCell::new(AttemptFactMemo::default())),
        );
        let err = bad_chain
            .evaluate(&base, &json!({}), &mut bad_reader, ok_plan)
            .expect_err(stem);
        assert!(err.to_string().contains(expected_substr), "{stem}: {err}");
    }
}

#[test]
fn per_attempt_memo_shares_facts_across_seats_and_next_calls_and_refreshes_on_new_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let project_root = dir.path().join("repo");
    let mw_dir = dir.path().join("mw");
    std::fs::create_dir_all(project_root.join(".rimz/team")).unwrap();
    std::fs::create_dir_all(&mw_dir).unwrap();
    std::fs::write(
        crate::harness::scratch::board_path(&project_root),
        "Stage: Build (@builder)\n",
    )
    .unwrap();

    std::fs::write(
        mw_dir.join("multi.js"),
        r#"
        export default function (req, ctx, next) {
            const m1 = ctx.machine;
            const s1 = ctx.reading("team.stage");
            next(req);
            const m2 = ctx.machine;
            const s2 = ctx.reading("team.stage");
            const s3 = ctx.reading("team.stage", { provider: "claude", account: "work" });
            if (m1 !== m2 || s1 !== s2 || s1 !== s3) {
                throw new Error(`fact changed across next calls: s1=${s1}, s2=${s2}, s3=${s3}`);
            }
            log(String(m1.memory_available_bytes) + ":" + s1);
            return next(req);
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("seat_opts.js"),
        r#"
        export default function (req, ctx, next) {
            const m1 = ctx.machine;
            const s1 = ctx.reading("team.stage", { provider: "claude", account: "work" });
            const s2 = ctx.reading("team.stage");
            if (s1 !== s2) {
                throw new Error(`fact changed across options: s1=${s1}, s2=${s2}`);
            }
            log(String(m1.memory_available_bytes) + ":" + s1);
            return next(req);
        }
        "#,
    )
    .unwrap();

    let workspace = dir_workspace(&project_root);
    let state = crate::StatePaths::for_project_root_under(&project_root, dir.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, dir.path());
    let machine = MachineConfig::default();
    let now = jiff::Timestamp::from_second(2_000_000_000).unwrap();
    let scope = LaunchFactScope {
        runtime: &runtime,
        state: &state,
        workspace: &workspace,
        machine: &machine,
    };
    let chain = Chain::load(&mw_dir, &["multi".to_owned()]).unwrap();
    let base = SeatRequest::for_profile("claude");
    let ok_plan = |_: &SeatRequest| {
        Ok::<_, String>(ResolvedPlan {
            fields: plan_fields_with_posture(Some("ask"), "host"),
            handle: (),
        })
    };

    let calls = Rc::new(std::cell::Cell::new(0usize));
    let mem_value = Rc::new(std::cell::Cell::new(Some(1000u64)));
    let make_host = || FakeMachineHost {
        cpu: None,
        io: None,
        memory_psi: None,
        memory_available: Rc::clone(&mem_value),
        disk_free: None,
        calls: Rc::clone(&calls),
    };

    let attempt1_memo = Rc::new(RefCell::new(AttemptFactMemo::default()));
    let mut seat0_reader =
        LaunchFactReader::new(scope, project_root.clone(), now, Rc::clone(&attempt1_memo))
            .with_machine_host(make_host());
    let board_path = crate::harness::scratch::board_path(&project_root);
    let mut seat0_next_calls = 0usize;
    let EvalOutcome::Plan(seat0) = chain
        .evaluate(&base, &json!({}), &mut seat0_reader, |_| {
            seat0_next_calls += 1;
            if seat0_next_calls == 1 {
                std::fs::write(&board_path, "Stage: Verify (@verifier)\n").unwrap();
            }
            Ok::<_, String>(ResolvedPlan {
                fields: plan_fields_with_posture(Some("ask"), "host"),
                handle: (),
            })
        })
        .unwrap()
    else {
        panic!("expected plan for seat 0");
    };
    assert_eq!(seat0.logs[0].message, "1000:Build");
    assert_eq!(calls.get(), 1);
    assert_eq!(
        seat0.facts,
        vec![
            FactKey::Property("machine".to_owned()),
            FactKey::Reading {
                key: "team.stage".to_owned(),
                provider: None,
                account: None,
            },
        ]
    );

    mem_value.set(Some(2000));

    let seat1_chain = Chain::load(&mw_dir, &["seat_opts".to_owned()]).unwrap();
    let mut seat1_reader =
        LaunchFactReader::new(scope, project_root.clone(), now, Rc::clone(&attempt1_memo))
            .with_machine_host(make_host());
    let EvalOutcome::Plan(seat1) = seat1_chain
        .evaluate(&base, &json!({}), &mut seat1_reader, ok_plan)
        .unwrap()
    else {
        panic!("expected plan for seat 1");
    };
    assert_eq!(
        seat1.logs[0].message, "1000:Build",
        "seat 1 in the same attempt must reuse seat 0's memoized facts"
    );
    assert_eq!(calls.get(), 1);
    assert_eq!(
        seat1.facts,
        vec![
            FactKey::Property("machine".to_owned()),
            FactKey::Reading {
                key: "team.stage".to_owned(),
                provider: None,
                account: None,
            },
        ]
    );
    let (direct_key, direct_val) = seat1_reader
        .read(&FactKey::Reading {
            key: "team.stage".to_owned(),
            provider: Some("claude".to_owned()),
            account: Some("work".to_owned()),
        })
        .unwrap();
    assert_eq!(
        direct_key,
        FactKey::Reading {
            key: "team.stage".to_owned(),
            provider: None,
            account: None,
        }
    );
    assert_eq!(direct_val, json!("Build"));

    let attempt2_memo = Rc::new(RefCell::new(AttemptFactMemo::default()));
    let mut retry_reader = LaunchFactReader::new(scope, project_root.clone(), now, attempt2_memo)
        .with_machine_host(make_host());
    let EvalOutcome::Plan(retry) = chain
        .evaluate(&base, &json!({}), &mut retry_reader, ok_plan)
        .unwrap()
    else {
        panic!("expected plan for retry attempt");
    };
    assert_eq!(
        retry.logs[0].message, "2000:Verify",
        "a fresh attempt must read fresh facts"
    );
    assert_eq!(calls.get(), 2);

    let empty_calls = Rc::new(std::cell::Cell::new(0usize));
    let mut empty_reader = LaunchFactReader::new(
        scope,
        project_root,
        now,
        Rc::new(RefCell::new(AttemptFactMemo::default())),
    )
    .with_machine_host(FakeMachineHost {
        cpu: None,
        io: None,
        memory_psi: None,
        memory_available: Rc::clone(&mem_value),
        disk_free: None,
        calls: Rc::clone(&empty_calls),
    });
    assert!(matches!(
        Chain::empty()
            .evaluate(&base, &json!({}), &mut empty_reader, ok_plan)
            .unwrap(),
        EvalOutcome::Plan(_)
    ));
    assert_eq!(empty_calls.get(), 0);
}

#[test]
fn reading_ctx_machine_and_ctx_reading_writes_nothing_and_starts_nothing() {
    use std::sync::atomic::Ordering::Relaxed;

    crate::testkit::read_only::run_in_sandbox(
        "RIMZ_TEST_MW_CONTEXT_READ_ONLY",
        "launcher::middleware::tests::reading_ctx_machine_and_ctx_reading_writes_nothing_and_starts_nothing",
        |env| {
            let project_root = env.home.join("repo");
            let mw_dir = env.rimz_home.join("middleware");
            let pressure_root = env.home.join("fake-proc");
            std::fs::create_dir_all(project_root.join(".git")).unwrap();
            std::fs::create_dir_all(project_root.join(".rimz/team")).unwrap();
            std::fs::create_dir_all(&mw_dir).unwrap();
            std::fs::create_dir_all(pressure_root.join("proc/pressure")).unwrap();
            std::fs::write(
                crate::harness::scratch::board_path(&project_root),
                "Stage: Review (@reviewer)\n",
            )
            .unwrap();
            std::fs::write(
                pressure_root.join("proc/pressure/cpu"),
                "some avg10=1.25 avg60=2.50 avg300=3.00 total=10\n",
            )
            .unwrap();
            std::fs::write(
                pressure_root.join("proc/pressure/io"),
                "some avg10=NaN avg60=0.00 avg300=0.00 total=0\n",
            )
            .unwrap();
            let project_root = std::fs::canonicalize(&project_root).unwrap();

            let workspace = dir_workspace(&project_root);
            let runtime = crate::RuntimePaths::for_project_root(&project_root).unwrap();
            let state = crate::StatePaths::for_project_root(&project_root).unwrap();

            let config_toml = format!(
                "[accounts.claude.work]\nhome = {:?}\n[accounts.use]\nclaude = \"work\"\n",
                env.home.join("claude-work")
            );
            let config_path = env.rimz_home.join("config.toml");
            std::fs::write(&config_path, &config_toml).unwrap();
            let machine =
                MachineConfig::parse_text(&config_path, &config_toml, &env.rimz_home).unwrap();

            let now = jiff::Timestamp::from_second(2_000_000_000).unwrap();
            let pr_cache = json!({
                "path_repos": { project_root.to_string_lossy().to_string(): "org/repo" },
                "repos": { "org/repo": { "ok": true, "refreshed_at_ms": 2_000_000_000_000u64 } },
                "states": {
                    project_root.to_string_lossy().to_string(): {
                        "state": "open",
                        "number": 7,
                        "ci": "passing",
                        "ci_sha": "abc1234",
                        "open": {
                            "head": "abc1234",
                            "auto_merge": false,
                            "mergeability": { "state": "mergeable", "head": "abc1234" },
                            "review": "approved",
                        }
                    }
                },
                "branch_ci": {},
                "branches": {
                    "org/repo": {
                        "main": { "pr": { "state": "open", "number": 1, "ci": "passing" }, "ci": "passing" }
                    }
                }
            });
            std::fs::create_dir_all(runtime.pr_state_path().parent().unwrap()).unwrap();
            std::fs::write(
                runtime.pr_state_path(),
                serde_json::to_string(&pr_cache).unwrap(),
            )
            .unwrap();

            let claude_work: crate::ids::LoginKey = "claude@work".parse().unwrap();
            crate::disk::atomic::write_temp_then_rename_cache(
                &crate::agents::account::RateLimitsCache::shared_path(&runtime),
                &crate::agents::account::RateLimitsCache {
                    entries: [(
                        claude_work.into(),
                        crate::agents::RateLimitCacheEntry {
                            limits: crate::agents::AgentRateLimits {
                                windows: vec![
                                    crate::agents::RateLimitWindow {
                                        duration_mins: Some(300),
                                        used_percentage: Some(25),
                                        observed_at: Some(now - jiff::SignedDuration::from_mins(5)),
                                        resets_at: Some(now + jiff::SignedDuration::from_hours(3)),
                                        ..Default::default()
                                    },
                                    crate::agents::RateLimitWindow {
                                        duration_mins: Some(10_080),
                                        used_percentage: Some(40),
                                        observed_at: Some(now - jiff::SignedDuration::from_mins(5)),
                                        resets_at: Some(now + jiff::SignedDuration::from_hours(48)),
                                        ..Default::default()
                                    },
                                ],
                            },
                            ..Default::default()
                        },
                    )]
                    .into_iter()
                    .collect(),
                    ..Default::default()
                },
            )
            .unwrap();

            std::fs::write(
                mw_dir.join("read_all.js"),
                r#"
                export default function (req, ctx, next) {
                    const m = ctx.machine;
                    if (m.pressure.cpu.avg10 !== 1.25 || m.pressure.cpu.avg60 !== 2.5) {
                        throw new Error("unexpected cpu pressure");
                    }
                    if (m.pressure.io !== null || m.pressure.memory !== null) {
                        throw new Error("expected null io/memory pressure");
                    }
                    if (m.disk_free_bytes !== 987654) {
                        throw new Error("unexpected disk_free_bytes: " + m.disk_free_bytes);
                    }
                    if (ctx.reading("team.stage") !== "Review") throw new Error("bad team.stage");
                    if (ctx.reading("team.stage[feat]") !== null) throw new Error("cold team.stage[feat] must be null");
                    if (ctx.reading("ci") !== null) throw new Error("bare ci on open PR must be null");
                    if (ctx.reading("ci[main]") !== "passed") throw new Error("bad ci[main]");
                    if (ctx.reading("pr") !== "open") throw new Error("bad pr");
                    if (ctx.reading("pr.queue") !== "none") throw new Error("bad pr.queue");
                    if (ctx.reading("pr.mergeable") !== "mergeable") throw new Error("bad pr.mergeable");
                    if (ctx.reading("pr.review") !== "approved") throw new Error("bad pr.review");
                    if (ctx.reading("window.5h.left", { provider: "claude" }) !== "75") throw new Error("bad 5h");
                    if (ctx.reading("window.7d.left", { provider: "claude" }) !== "60") throw new Error("bad 7d");
                    return next(req);
                }
                "#,
            )
            .unwrap();
            std::fs::write(
                mw_dir.join("missing_disk.js"),
                r#"
                export default function (req, ctx, next) {
                    if (ctx.machine.disk_free_bytes !== null) {
                        throw new Error("nonexistent checkout must yield disk_free_bytes: null");
                    }
                    return next(req);
                }
                "#,
            )
            .unwrap();

            let mut frame_env = crate::utils::env::snapshot();
            frame_env.insert(
                "RIMZ_TEST_PRESSURE_ROOT".to_owned(),
                pressure_root.to_string_lossy().into_owned(),
            );
            frame_env.insert(
                "RIMZ_TEST_DISK_SPACE".to_owned(),
                "987654,2000000".to_owned(),
            );
            crate::utils::env::with_frame(frame_env, project_root.clone(), || {
                let chain = Chain::load(&mw_dir, &["read_all".to_owned()]).unwrap();
                let missing_chain = Chain::load(&mw_dir, &["missing_disk".to_owned()]).unwrap();
                let roots = [
                    env.home.as_path(),
                    env.xdg_state.as_path(),
                    env.xdg_cache.as_path(),
                    env.xdg_runtime.as_path(),
                    state.root.as_path(),
                    runtime.root.as_path(),
                ];
                let before = crate::testkit::read_only::snapshot_tree(&roots);
                let spawns_before = crate::proc::testkit::spawn_count();
                let loads_before = crate::testkit::WORK_COUNTERS
                    .machine_config_loads
                    .load(Relaxed);

                let input = build_launch_ctx_input(
                    &chain,
                    LaunchCtxParams {
                        starter: Starter::Human,
                        workflow_pin: None,
                        loop_task: None,
                        fire_env: None,
                        has_loop_fire: false,
                        caller: None,
                        paths: LaunchCtxPaths::Settled {
                            checkout: &project_root,
                            worktree_name: None,
                        },
                        facts: LaunchFactScope {
                            runtime: &runtime,
                            state: &state,
                            workspace: &workspace,
                            machine: &machine,
                        },
                        fact_memo: None,
                        now,
                    },
                )
                .unwrap()
                .unwrap();
                let base = vec![
                    SeatRequest::for_profile("claude"),
                    SeatRequest::for_profile("claude"),
                ];
                let mut builder = SeatCtxBuilder::new(&input, None, &base).unwrap();
                for (seat_idx, seat_request) in base.iter().enumerate() {
                    let seat_ctx = builder.seat_ctx(seat_idx, None, None, None);
                    let SeatEvalOutcome::Accepted { .. } = evaluate_seat(
                        &chain,
                        "claude",
                        seat_request,
                        &seat_ctx,
                        Some(builder.facts_mut()),
                        |_| Ok(((), plan_fields_with_posture(Some("ask"), "host"))),
                    )
                    .unwrap() else {
                        panic!("expected accepted outcome");
                    };
                }

                let mut missing_reader = LaunchFactReader::new(
                    LaunchFactScope {
                        runtime: &runtime,
                        state: &state,
                        workspace: &workspace,
                        machine: &machine,
                    },
                    project_root.join("does-not-exist-yet"),
                    now,
                    Rc::new(RefCell::new(AttemptFactMemo::default())),
                );
                assert!(matches!(
                    missing_chain
                        .evaluate(&base[0], &json!({}), &mut missing_reader, |_| {
                            Ok::<_, String>(ResolvedPlan {
                                fields: plan_fields_with_posture(Some("ask"), "host"),
                                handle: (),
                            })
                        })
                        .unwrap(),
                    EvalOutcome::Plan(_)
                ));

                let after = crate::testkit::read_only::snapshot_tree(&roots);
                assert_eq!(before, after, "reading ctx facts must write nothing");
                assert!(
                    !env.sentinel.exists(),
                    "reading ctx facts must start no stubbed binary"
                );
                assert_eq!(
                    crate::proc::testkit::spawn_count() - spawns_before,
                    0,
                    "reading ctx facts must spawn no process"
                );
                assert_eq!(
                    crate::testkit::WORK_COUNTERS
                        .machine_config_loads
                        .load(Relaxed)
                        - loads_before,
                    0,
                    "reading ctx facts must not reload machine config"
                );
            });
        },
    );
}
