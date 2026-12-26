use std::time::Duration;

use super::*;
use crate::agents::{LaunchParams, LaunchRecord, PermissionMode, TierStamp};
use crate::config::Isolation;
use crate::config::tiers::ModelTier;
use crate::harness::spec::Cell;
use crate::ids::{AgentKind, LoginName, WorkflowRunId};
use crate::launcher::seat_resolver::{ResolveFacts, SeatReadiness};

fn no_selection() -> &'static RoomSelection {
    static SELECTION: std::sync::LazyLock<RoomSelection> =
        std::sync::LazyLock::new(|| Ok(crate::agents::RoomAccounts::default()));
    &SELECTION
}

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
            room_accounts: no_selection(),
        },
        fact_memo: Rc::new(RefCell::new(AttemptFactMemo::default())),
        context_override: None,
        exclude_launch: None,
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

    builder.record_plan(0, serde_json::json!({ "kind": "claude" }), &BTreeSet::new());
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
    assert_eq!(ctx1["seat"]["source"]["labels"], serde_json::json!([]));

    source_agent.labels = ["heavy", "acct:work"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let labeled_source = seat_source_context(&source_agent, std::slice::from_ref(&source_agent));
    let ctx2 = builder.seat_ctx(1, Some("worker"), None, Some(&labeled_source));
    assert_eq!(
        ctx2["seat"]["source"]["labels"],
        serde_json::json!(["acct:work", "heavy"])
    );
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
    let origin =
        LaunchOriginContext::resolve(Starter::Human, None, Some("nightly"), None, false, false);
    let make_params = |worktree_name: Option<&'static str>| LaunchCtxParams {
        origin: &origin,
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
            room_accounts: no_selection(),
        },
        fact_memo: None,
        now,
        context_override: None,
        exclude_launch: None,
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
fn evaluate_seat_builds_middleware_stamp_for_edits_and_notes() {
    let dir = tempfile::tempdir().unwrap();
    let write_mw = |stem: &str, body: &str| {
        std::fs::write(dir.path().join(format!("{stem}.js")), body).unwrap();
        Chain::load(dir.path(), &[stem.to_owned()]).unwrap()
    };
    let resolve = |_req: &SeatRequest| -> std::result::Result<((), PlanFields), ResolveSeatError> {
        Ok(((), plan_fields_with_posture(Some("ask"), "host")))
    };
    let mut base = SeatRequest::for_profile("worker");
    base.max_turns = Some(5);
    let ctx = serde_json::json!({});

    let passthrough = write_mw("pass", "export default (req, _ctx, next) => next(req);\n");
    let SeatEvalOutcome::Accepted { stamp, .. } =
        evaluate_seat(&passthrough, "worker", &base, &ctx, None, resolve)
            .result
            .unwrap()
    else {
        panic!("expected accepted outcome");
    };
    assert!(stamp.is_none());

    let note_only = write_mw(
        "note_only",
        "export default (req, _ctx, next) => note(next(req), 'checked capacity');\n",
    );
    let SeatEvalOutcome::Accepted { stamp, .. } =
        evaluate_seat(&note_only, "worker", &base, &ctx, None, resolve)
            .result
            .unwrap()
    else {
        panic!("expected accepted outcome");
    };
    let note_stamp = stamp.expect("note-only seat must be stamped");
    assert!(note_stamp.changes.is_empty());
    assert_eq!(note_stamp.notes, vec!["checked capacity"]);
    assert!(!note_stamp.records_assist());

    let rewrite = write_mw(
        "rewrite",
        "export default (req, _ctx, next) => note(next({ ...req, model: 'sonnet', mode: 'auto-approve', budget: '$20/day', timeout: '90m', maxTurns: 12, fast: true }), 'moved to sonnet');\n",
    );
    let SeatEvalOutcome::Accepted { stamp, .. } =
        evaluate_seat(&rewrite, "worker", &base, &ctx, None, resolve)
            .result
            .unwrap()
    else {
        panic!("expected accepted outcome");
    };
    let edit_stamp = stamp.expect("edited seat must be stamped");
    assert!(edit_stamp.records_assist());
    assert_eq!(
        serde_json::to_value(&edit_stamp).unwrap(),
        serde_json::json!({
            "changes": [
                {"field": "model", "before": null, "after": "sonnet"},
                {"field": "mode", "before": null, "after": "auto-approve"},
                {"field": "budget", "before": null, "after": "$20/day"},
                {"field": "timeout", "before": null, "after": "90m"},
                {"field": "maxTurns", "before": 5, "after": 12},
                {"field": "fast", "before": null, "after": true}
            ],
            "notes": ["moved to sonnet"]
        })
    );

    let label_only = write_mw(
        "label_only",
        "export default (req, _ctx, next) => label(label(next(req), 'heavy'), 'acct:work');\n",
    );
    let SeatEvalOutcome::Accepted {
        stamp,
        labels,
        plan_json,
        ..
    } = evaluate_seat(&label_only, "worker", &base, &ctx, None, resolve)
        .result
        .unwrap()
    else {
        panic!("expected accepted outcome");
    };
    assert!(stamp.is_none(), "label-only seat must not be stamped");
    assert_eq!(
        labels,
        ["acct:work", "heavy"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
    assert_eq!(
        plan_json["labels"],
        serde_json::json!(["acct:work", "heavy"])
    );

    let SeatEvalOutcome::Accepted { stamp, labels, .. } =
        evaluate_seat(&Chain::empty(), "worker", &base, &ctx, None, resolve)
            .result
            .unwrap()
    else {
        panic!("expected empty-chain accepted outcome");
    };
    assert!(stamp.is_none());
    assert!(labels.is_empty());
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
        evaluate_seat(&probe_then_switch, "safe", &base, &ctx, None, resolve)
            .result
            .unwrap()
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
        evaluate_seat(&direct_switch, "safe", &base, &ctx, None, resolve)
            .result
            .unwrap()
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
        evaluate_seat(&same_posture, "safe", &base, &ctx, None, resolve)
            .result
            .unwrap()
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
        evaluate_seat(&budget_only, "safe", &base, &ctx, None, resolve)
            .result
            .unwrap()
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
            room_accounts: no_selection(),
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

    let eval = chain.evaluate(&base, &json!({}), &mut reader, |_| {
        Ok::<_, String>(ResolvedPlan {
            fields: plan_fields_with_posture(Some("ask"), "host"),
            handle: (),
        })
    });
    assert!(matches!(eval.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(calls.get(), 1);
    assert_eq!(
        eval.trace.facts,
        vec![FactKey::Property("machine".to_owned())]
    );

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
        room_accounts: no_selection(),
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
    let eval = chain.evaluate(&base, &json!({}), &mut reader, ok_plan);
    assert!(matches!(eval.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(eval.trace.facts.len(), 14);
    assert!(eval.trace.facts.contains(&FactKey::Reading {
        key: "ci[main]".to_owned(),
        provider: None,
        account: None,
    }));
    assert!(!eval.trace.facts.contains(&FactKey::Reading {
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
        let eval = ci_chain.evaluate(&base, &json!({}), &mut reader, ok_plan);
        assert!(matches!(eval.outcome.unwrap(), EvalOutcome::Plan(_)));
        assert_eq!(eval.trace.logs[0].message, expected);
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
            .outcome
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
            .outcome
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
        room_accounts: no_selection(),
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
    let seat0 = chain.evaluate(&base, &json!({}), &mut seat0_reader, |_| {
        seat0_next_calls += 1;
        if seat0_next_calls == 1 {
            std::fs::write(&board_path, "Stage: Verify (@verifier)\n").unwrap();
        }
        Ok::<_, String>(ResolvedPlan {
            fields: plan_fields_with_posture(Some("ask"), "host"),
            handle: (),
        })
    });
    assert!(matches!(seat0.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(seat0.trace.logs[0].message, "1000:Build");
    assert_eq!(calls.get(), 1);
    assert_eq!(
        seat0.trace.facts,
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
    let seat1 = seat1_chain.evaluate(&base, &json!({}), &mut seat1_reader, ok_plan);
    assert!(matches!(seat1.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(
        seat1.trace.logs[0].message, "1000:Build",
        "seat 1 in the same attempt must reuse seat 0's memoized facts"
    );
    assert_eq!(calls.get(), 1);
    assert_eq!(
        seat1.trace.facts,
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
    let retry = chain.evaluate(&base, &json!({}), &mut retry_reader, ok_plan);
    assert!(matches!(retry.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(
        retry.trace.logs[0].message, "2000:Verify",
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
            .outcome
            .unwrap(),
        EvalOutcome::Plan(_)
    ));
    assert_eq!(empty_calls.get(), 0);
}

fn install_claude_home(root: &Path, dir_name: &str) -> PathBuf {
    let home = root.join(dir_name);
    std::fs::create_dir_all(&home).unwrap();
    let login = crate::agents::ProviderLogin::named(
        AgentKind::new_unchecked("claude"),
        "work".parse().unwrap(),
        home.clone(),
    )
    .unwrap();
    let base_env = BTreeMap::from([
        ("HOME".to_owned(), root.to_string_lossy().into_owned()),
        ("RIMZ_HOME".to_owned(), root.to_string_lossy().into_owned()),
    ]);
    let login_env = login.env(&base_env);
    crate::agents::find_definition("claude")
        .unwrap()
        .install_hooks(&login_env, Default::default())
        .unwrap();
    home
}

#[test]
fn ctx_accounts_exposes_declared_cached_rows_frozen_memoized_and_traced() {
    use std::sync::atomic::Ordering::Relaxed;

    struct InventoryHost {
        inventory: Option<BTreeMap<crate::ids::LoginKey, crate::room::LoginLiveAgents>>,
        reads: Rc<RefCell<Vec<jiff::Timestamp>>>,
    }

    impl MachineHost for InventoryHost {
        fn pressure(
            &self,
            _resource: crate::proc::pressure::Resource,
        ) -> Option<crate::proc::pressure::Pressure> {
            None
        }

        fn memory_available_bytes(&self) -> Option<u64> {
            None
        }

        fn disk_free_bytes(&self, _checkout: &Path) -> Option<u64> {
            None
        }

        fn account_agents(
            &self,
            now: jiff::Timestamp,
        ) -> Option<BTreeMap<crate::ids::LoginKey, crate::room::LoginLiveAgents>> {
            self.reads.borrow_mut().push(now);
            self.inventory.clone()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let project_root = dir.path().join("repo");
    let mw_dir = dir.path().join("mw");
    std::fs::create_dir_all(&project_root).unwrap();
    std::fs::create_dir_all(&mw_dir).unwrap();

    let workspace = dir_workspace(&project_root);
    let state = crate::StatePaths::for_project_root_under(&project_root, dir.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, dir.path());
    runtime.ensure_shared_dirs().unwrap();

    let now = jiff::Timestamp::from_second(2_000_000_000).unwrap();
    let now_ms = now.as_millisecond() as u64;
    let work_home = install_claude_home(dir.path(), "claude-work");
    let no_home = dir.path().join("claude-no-home");
    let no_hooks = dir.path().join("claude-no-hooks");
    std::fs::create_dir_all(&no_hooks).unwrap();
    let config_toml = format!(
        r#"
[accounts.claude.work]
home = {work_home:?}
history = "standalone"
budget = "25/day"

[accounts.claude.no_home]
home = {no_home:?}

[accounts.claude.no_hooks]
home = {no_hooks:?}

[accounts.use]
claude = "missing"
"#
    );
    let mut machine =
        MachineConfig::parse_text(&dir.path().join("config.toml"), &config_toml, dir.path())
            .unwrap();
    machine.accounts.codex.insert(
        "bad".parse().unwrap(),
        crate::config::NamedAccount {
            home: Some(PathBuf::from("relative")),
            ..Default::default()
        },
    );

    let work_key: crate::ids::LoginKey = "claude@work".parse().unwrap();
    let mut accounts = crate::agents::account::AccountsCache::default();
    accounts.logins.insert(
        work_key.clone(),
        crate::agents::account::ProviderRecord {
            ok: true,
            probed_at_ms: now_ms,
            login: Some(crate::agents::account::RecordedLogin::LoggedIn),
            account: Some(crate::agents::AgentAccount {
                plan: Some("max_5x".to_owned()),
                plan_name: Some("Max 5x".to_owned()),
                metered: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    crate::disk::atomic::write_temp_then_rename_cache(&runtime.shared_accounts_path(), &accounts)
        .unwrap();

    let observed = now - jiff::SignedDuration::from_mins(5);
    crate::disk::atomic::write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(&runtime),
        &crate::agents::account::RateLimitsCache {
            entries: [(
                work_key.clone().into(),
                crate::agents::RateLimitCacheEntry {
                    limits: crate::agents::AgentRateLimits {
                        windows: vec![
                            crate::agents::RateLimitWindow {
                                duration_mins: Some(300),
                                used_percentage: Some(30),
                                observed_at: Some(observed),
                                resets_at: Some(now + jiff::SignedDuration::from_hours(2)),
                                ..Default::default()
                            },
                            crate::agents::RateLimitWindow {
                                duration_mins: Some(10_080),
                                used_percentage: Some(45),
                                observed_at: Some(observed),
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

    let mut credits = crate::agents::credits::CreditsCache::default();
    credits.logins.insert(
        work_key.clone(),
        crate::agents::credits::ProviderCreditsEntry {
            ok: true,
            observed_at_ms: now_ms.saturating_sub(30_000),
            extra_credits: Some(crate::agents::ExtraCredits::known(
                Some(3.0),
                Some(17.0),
                Some(20.0),
            )),
            reset_credits: Some(crate::agents::ResetCredits {
                count: 1,
                soonest_expiry: Some(now + jiff::SignedDuration::from_hours(6)),
                expiries: vec![now + jiff::SignedDuration::from_hours(6)],
                effect: crate::agents::RedeemEffect::KeepsSchedule,
                grants: Vec::new(),
            }),
            ..Default::default()
        },
    );
    crate::disk::atomic::write_temp_then_rename_cache(&runtime.shared_credits_path(), &credits)
        .unwrap();

    let inventory = BTreeMap::from([(
        work_key.clone(),
        crate::room::LoginLiveAgents {
            counts: crate::room::AgentStateCounts {
                running: 1,
                waiting: 0,
                idle: 0,
                hibernated: 2,
            },
            awake: vec![crate::room::AwakeAgent {
                id: "coder-1".into(),
                name: Some("coder".to_owned()),
                workspace_id: crate::ids::WorkspaceId::parse("ws_000000000000000000000001")
                    .unwrap(),
                state: crate::room::AwakeAgentState::Running,
                last_activity: now - jiff::SignedDuration::from_mins(1),
            }],
        },
    )]);
    let inventory_reads = Rc::new(RefCell::new(Vec::new()));
    let inventory_host = |inventory| InventoryHost {
        inventory,
        reads: Rc::clone(&inventory_reads),
    };

    let day_cutoff_secs = now
        .to_zoned_datetime(machine.time_zone())
        .start_of_day()
        .unwrap()
        .timestamp()
        .as_second() as u64;
    let day_spend = crate::agents::SpendWindow {
        usd: 4.5,
        ..Default::default()
    };
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_provider_spending_path(),
        &crate::agents::spending::ProviderSpendingCache {
            day_cutoff_secs,
            day_by_login: [(work_key.clone(), day_spend.clone())]
                .into_iter()
                .collect(),
            spending: crate::agents::spending::Spending {
                by_login: [(
                    work_key.clone(),
                    crate::agents::SpendTally {
                        headline: day_spend,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();

    std::fs::write(
        mw_dir.join("untouched.js"),
        r#"
        export default function (req, ctx, next) {
            if (Object.keys(ctx).includes("accounts") || JSON.stringify(ctx).includes("accounts")) {
                throw new Error("accounts must stay non-enumerable");
            }
            return next(req);
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("accounts.js"),
        r#"
        export default function (req, ctx, next) {
            const first = ctx.accounts;
            if (!Array.isArray(first) || !Object.isFrozen(first)) {
                throw new Error("accounts must be a frozen array");
            }
            const work = first.find(row => row.account === "claude@work");
            if (!work || !Object.isFrozen(work)) throw new Error("missing frozen claude@work");
            const expectedKeys = [
                "account", "active", "active_error", "active_source", "agent_states", "agents",
                "awake_agents", "capacity", "day_budget",
                "extra_credits", "kind", "login", "month_budget", "plan", "plan_key",
                "plan_label", "reset_credits", "spend_step", "status", "window_readings",
                "windows"
            ];
            const gotKeys = Object.keys(work).sort();
            if (JSON.stringify(gotKeys) !== JSON.stringify(expectedKeys)) {
                throw new Error("unexpected keys: " + JSON.stringify(gotKeys));
            }
            if (work.active || work.active_source !== null || !work.active_error.includes("missing")) {
                throw new Error("unexpected selection: " + JSON.stringify(work));
            }
            if (work.kind !== "claude" || work.status !== "ready" || work.login !== "logged_in") {
                throw new Error("unexpected identity/status: " + JSON.stringify(work));
            }
            if (work.plan !== "max_5x" || work.plan_label !== "Claude Max 5x" || work.plan_key !== "max") {
                throw new Error("unexpected plan: " + JSON.stringify(work));
            }
            if (!work.capacity || work.capacity.unit !== "claude_pro_week_percent") {
                throw new Error("unexpected capacity: " + JSON.stringify(work.capacity));
            }
            if (work.window_readings["5h"].remaining_percentage !== 70
                || work.window_readings["7d"].remaining_percentage !== 55) {
                throw new Error("unexpected window_readings: " + JSON.stringify(work.window_readings));
            }
            if (work.windows.length !== 2 || work.windows[0].state !== "active" || !work.windows[0].observed_at) {
                throw new Error("unexpected windows: " + JSON.stringify(work.windows));
            }
            if (work.spend_step !== "subscription" || !work.extra_credits || !work.reset_credits) {
                throw new Error("unexpected credits/step: " + JSON.stringify(work));
            }
            if (!work.day_budget || work.day_budget.cap_usd !== 25 || work.day_budget.spend_usd !== 4.5 || work.month_budget !== null) {
                throw new Error("unexpected budgets: " + JSON.stringify(work));
            }
            const states = work.agent_states;
            if (work.agents !== 3 || states.running !== 1 || states.waiting !== 0
                || states.idle !== 0 || states.hibernated !== 2) {
                throw new Error("unexpected agent counts: " + JSON.stringify(work));
            }
            const awake = work.awake_agents;
            if (awake.length !== 1 || awake[0].id !== "coder-1" || awake[0].name !== "coder"
                || awake[0].workspace_id !== "ws_000000000000000000000001"
                || awake[0].state !== "running" || awake[0].last_activity !== "2033-05-18T03:32:20Z") {
                throw new Error("unexpected awake_agents: " + JSON.stringify(awake));
            }
            const noHome = first.find(row => row.account === "claude@no_home");
            const noHooks = first.find(row => row.account === "claude@no_hooks");
            if (!noHome || noHome.status !== "home_missing") {
                throw new Error("expected home_missing for claude@no_home: " + JSON.stringify(noHome));
            }
            const idle = noHome.agent_states;
            if (noHome.agents !== 0 || idle.running !== 0 || idle.waiting !== 0 || idle.idle !== 0
                || idle.hibernated !== 0 || !Array.isArray(noHome.awake_agents)
                || noHome.awake_agents.length !== 0) {
                throw new Error("an account outside the inventory reads zero: " + JSON.stringify(noHome));
            }
            if (!noHooks || noHooks.status !== "hooks_missing") {
                throw new Error("expected hooks_missing for claude@no_hooks: " + JSON.stringify(noHooks));
            }
            if (first.some(row => row.account === "claude@missing" || row.kind === "codex")) {
                throw new Error("invalid kinds and undeclared selections must be excluded");
            }
            next(req);
            if (ctx.accounts !== first) throw new Error("ctx.accounts identity changed across next");
            log(work.login + ":" + String(work.window_readings["5h"].remaining_percentage));
            return next(req);
        }
        "#,
    )
    .unwrap();

    let facts = ResolveFacts::read(&runtime, &state, &project_root, &machine, now);
    let scope = LaunchFactScope {
        runtime: &runtime,
        state: &state,
        workspace: &workspace,
        machine: &machine,
        room_accounts: &facts.room_accounts,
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

    let untouched_chain = Chain::load(&mw_dir, &["untouched".to_owned()]).unwrap();
    let mut untouched_reader = LaunchFactReader::new(
        scope,
        project_root.clone(),
        now,
        Rc::new(RefCell::new(AttemptFactMemo::default())),
    )
    .with_machine_host(inventory_host(Some(inventory.clone())));
    let untouched = untouched_chain.evaluate(&base, &json!({}), &mut untouched_reader, ok_plan);
    assert!(matches!(untouched.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert!(untouched.trace.facts.is_empty());
    assert!(inventory_reads.borrow().is_empty());

    let chain = Chain::load(&mw_dir, &["accounts".to_owned()]).unwrap();
    let attempt1_memo = Rc::new(RefCell::new(AttemptFactMemo::default()));
    let mut seat0_reader =
        LaunchFactReader::new(scope, project_root.clone(), now, Rc::clone(&attempt1_memo))
            .with_machine_host(inventory_host(Some(inventory.clone())));
    let seat0 = chain.evaluate(&base, &json!({}), &mut seat0_reader, ok_plan);
    assert!(matches!(seat0.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(*inventory_reads.borrow(), vec![now]);
    assert_eq!(
        seat0.trace.facts,
        vec![FactKey::Property("accounts".to_owned())]
    );
    assert_eq!(seat0.trace.logs[0].message, "logged_in:70");

    crate::disk::atomic::write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(&runtime),
        &crate::agents::account::RateLimitsCache {
            entries: [(
                work_key.clone().into(),
                crate::agents::RateLimitCacheEntry {
                    limits: crate::agents::AgentRateLimits {
                        windows: vec![
                            crate::agents::RateLimitWindow {
                                duration_mins: Some(300),
                                used_percentage: Some(80),
                                observed_at: Some(observed),
                                resets_at: Some(now + jiff::SignedDuration::from_hours(2)),
                                ..Default::default()
                            },
                            crate::agents::RateLimitWindow {
                                duration_mins: Some(10_080),
                                used_percentage: Some(45),
                                observed_at: Some(observed),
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

    let mut seat1_reader = LaunchFactReader::new(
        scope,
        project_root.join("other-checkout"),
        now,
        Rc::clone(&attempt1_memo),
    )
    .with_machine_host(inventory_host(Some(inventory)));
    let seat1 = chain.evaluate(&base, &json!({}), &mut seat1_reader, ok_plan);
    assert!(matches!(seat1.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(
        seat1.trace.logs[0].message, "logged_in:70",
        "seat 1 in same attempt must reuse memoized ctx.accounts"
    );
    assert_eq!(*inventory_reads.borrow(), vec![now]);

    std::fs::write(
        mw_dir.join("accounts_retry.js"),
        r#"
        export default function (req, ctx, next) {
            const work = ctx.accounts.find(row => row.account === "claude@work");
            log(String(work.window_readings["5h"].remaining_percentage));
            log(JSON.stringify(["agents", "agent_states", "awake_agents"].map(key => key in work && work[key] === null)));
            return next(req);
        }
        "#,
    )
    .unwrap();
    let retry_chain = Chain::load(&mw_dir, &["accounts_retry".to_owned()]).unwrap();
    let mut retry_reader = LaunchFactReader::new(
        scope,
        project_root,
        now,
        Rc::new(RefCell::new(AttemptFactMemo::default())),
    )
    .with_machine_host(inventory_host(None));
    let retry = retry_chain.evaluate(&base, &json!({}), &mut retry_reader, ok_plan);
    assert!(matches!(retry.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(retry.trace.logs[0].message, "20");
    assert_eq!(retry.trace.logs[1].message, "[true,true,true]");
    assert_eq!(*inventory_reads.borrow(), vec![now, now]);
    assert_eq!(
        crate::testkit::WORK_COUNTERS
            .machine_config_loads
            .load(Relaxed)
            - loads_before,
        0
    );
}

struct AccountRoom {
    dir: tempfile::TempDir,
    workspace: crate::ResolvedWorkspace,
    state: crate::StatePaths,
    runtime: crate::RuntimePaths,
    machine: MachineConfig,
}

struct AccountRead {
    rows: Vec<Value>,
    plan_account: std::result::Result<String, String>,
}

impl AccountRoom {
    fn new(machine_use: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project_root = std::fs::canonicalize(dir.path()).unwrap().join("repo");
        std::fs::create_dir_all(project_root.join(".rimz")).unwrap();
        std::fs::create_dir_all(dir.path().join("mw")).unwrap();
        std::fs::write(
            dir.path().join("mw/selection.js"),
            r#"
            export default function (req, ctx, next) {
                for (const { account, active, active_source, active_error } of ctx.accounts) {
                    log(JSON.stringify({ account, active, active_source, active_error }));
                }
                const plan = next(req);
                log(JSON.stringify(plan.account));
                return plan;
            }
            "#,
        )
        .unwrap();
        let declared: String = ["claude.spare", "claude.work", "codex.team", "grok.lab"]
            .iter()
            .map(|account| format!("[{account}]\nhome = {:?}\n", dir.path().join(account)))
            .collect();
        let state = crate::StatePaths::for_project_root_under(&project_root, dir.path()).unwrap();
        state.ensure_dirs().unwrap();
        Self {
            workspace: dir_workspace(&project_root),
            runtime: crate::RuntimePaths::for_state_under(&state, dir.path()),
            state,
            machine: MachineConfig {
                accounts: toml::from_str(&format!("{declared}[use]\n{machine_use}")).unwrap(),
                ..Default::default()
            },
            dir,
        }
    }

    fn pin(&self, kind: &str, name: &str) {
        let mut record = crate::workspace::record::WorkspaceRecord::from_resolved(&self.workspace);
        record
            .pins
            .insert(AgentKind::new_unchecked(kind), name.parse().unwrap());
        crate::workspace::record::write(&self.state, &record).unwrap();
    }

    fn select_in_project(&self, kind: &str, name: &str) {
        std::fs::write(
            self.workspace.project_root.join(".rimz/config.toml"),
            format!("[accounts]\n{kind} = {name:?}\n"),
        )
        .unwrap();
    }

    fn launch(&self, kind: &str, parent: Option<&AgentState>) -> AccountRead {
        use crate::harness::plan::EmbeddedAdmission;
        use crate::harness::seat::LaunchKnobs;
        use crate::launcher::seat_resolver::{SeatContext, SupervisedSeatContext, resolve_seat};

        let project_root = &self.workspace.project_root;
        let now = jiff::Timestamp::from_second(2_000_000_000).unwrap();
        let chain = Chain::load(&self.dir.path().join("mw"), &["selection".to_owned()]).unwrap();
        let effective = crate::config::effective::load_with_roots(
            &self.machine,
            project_root,
            &self.dir.path().join("config-home"),
        )
        .unwrap();
        let facts =
            ResolveFacts::read(&self.runtime, &self.state, project_root, &self.machine, now);
        let origin =
            LaunchOriginContext::resolve(Starter::Human, None, None, None, false, parent.is_some());
        let input = build_launch_ctx_input(
            &chain,
            LaunchCtxParams {
                origin: &origin,
                caller: parent,
                paths: LaunchCtxPaths::Settled {
                    checkout: project_root,
                    worktree_name: None,
                },
                facts: LaunchFactScope {
                    runtime: &self.runtime,
                    state: &self.state,
                    workspace: &self.workspace,
                    machine: &self.machine,
                    room_accounts: &facts.room_accounts,
                },
                fact_memo: None,
                now,
                context_override: None,
                exclude_launch: None,
            },
        )
        .unwrap()
        .unwrap();
        let base = SeatRequest::for_profile(kind);
        let mut builder = SeatCtxBuilder::new(&input, None, std::slice::from_ref(&base)).unwrap();
        let seat_ctx = builder.seat_ctx(0, None, None, None);
        let report = evaluate_seat(
            &chain,
            kind,
            &base,
            &seat_ctx,
            Some(builder.facts_mut()),
            |request| {
                let seat = resolve_seat(
                    request,
                    SeatContext::Supervised(SupervisedSeatContext {
                        prompt: "fix it",
                        subagent: parent.is_some(),
                        subagent_profile: false,
                        background: false,
                        team_seat_alone: false,
                        call: None,
                        knobs: &LaunchKnobs::default(),
                        caller: parent,
                        lane: None,
                        parent_isolation: None,
                        machine: &self.machine,
                        effective: &effective,
                        embedded: EmbeddedAdmission::None,
                    }),
                    &facts,
                )?;
                Ok(((), build_plan_fields(&seat)))
            },
        );
        let mut logs: Vec<Value> = report
            .trace
            .unwrap()
            .logs
            .iter()
            .map(|log| serde_json::from_str(&log.message).unwrap())
            .collect();
        AccountRead {
            plan_account: match report.result {
                Ok(_) => Ok(logs.pop().unwrap().as_str().unwrap().to_owned()),
                Err(err) => Err(err.source.to_string()),
            },
            rows: logs,
        }
    }
}

impl AccountRead {
    fn of(&self, kind: &str) -> Vec<&Value> {
        self.rows
            .iter()
            .filter(|row| {
                let key: crate::ids::LoginKey =
                    serde_json::from_value(row["account"].clone()).unwrap();
                key.kind.as_str() == kind
            })
            .collect()
    }
}

fn selection_row(account: &str, source: Option<&str>, error: Option<&str>) -> Value {
    json!({
        "account": account,
        "active": source.is_some(),
        "active_source": source,
        "active_error": error,
    })
}

#[test]
fn ctx_accounts_name_the_room_account_and_the_layer_that_chose_it() {
    let room = AccountRoom::new("codex = \"default\"\ngrok = \"lab\"\n");
    room.pin("claude", "work");
    room.select_in_project("codex", "team");
    crate::trust::grant(&room.workspace.project_root).unwrap();

    for (kind, name, source) in [
        ("claude", "work", "pinned"),
        ("codex", "team", "project"),
        ("grok", "lab", "machine"),
        ("pi", "default", "provider"),
    ] {
        let read = room.launch(kind, None);
        assert_eq!(read.plan_account.as_deref(), Ok(name), "{kind}");
        let active: Vec<&Value> = read
            .of(kind)
            .into_iter()
            .filter(|row| row["active"] != false)
            .collect();
        assert_eq!(
            active,
            [&selection_row(
                &format!("{kind}@{name}"),
                Some(source),
                None
            )],
            "{kind}"
        );
        assert_eq!(
            read.of("claude"),
            [
                &selection_row("claude@default", None, None),
                &selection_row("claude@spare", None, None),
                &selection_row("claude@work", Some("pinned"), None),
            ]
        );
    }
}

#[test]
fn ctx_accounts_tell_a_machine_choice_of_default_from_no_choice() {
    for (machine_use, source) in [("claude = \"default\"\n", "machine"), ("", "provider")] {
        let read = AccountRoom::new(machine_use).launch("claude", None);
        assert_eq!(read.plan_account.as_deref(), Ok("default"), "{source}");
        assert_eq!(
            read.of("claude"),
            [
                &selection_row("claude@default", Some(source), None),
                &selection_row("claude@spare", None, None),
                &selection_row("claude@work", None, None),
            ]
        );
    }
}

#[test]
fn ctx_accounts_carry_a_refused_selection_on_every_row_of_its_kind() {
    let undeclared = AccountRoom::new("");
    undeclared.pin("claude", "gone");
    let held = AccountRoom::new("");
    held.select_in_project("claude", "work");
    for (room, expected) in [
        (undeclared, "gone"),
        (held, "rimz trust grant account:claude"),
    ] {
        let read = room.launch("claude", None);
        let refusal = read.plan_account.as_deref().unwrap_err();
        assert!(refusal.contains(expected), "{refusal}");
        assert_eq!(
            read.of("claude"),
            [
                &selection_row("claude@default", None, Some(refusal)),
                &selection_row("claude@spare", None, Some(refusal)),
                &selection_row("claude@work", None, Some(refusal)),
            ]
        );
        assert_eq!(
            read.of("codex"),
            [
                &selection_row("codex@default", Some("provider"), None),
                &selection_row("codex@team", None, None),
            ]
        );
    }

    let unreadable = AccountRoom::new("");
    std::fs::write(&unreadable.state.workspace_record, "{").unwrap();
    let read = unreadable.launch("claude", None);
    let refusal = read.plan_account.as_deref().unwrap_err();
    assert!(!read.of("claude").is_empty() && !read.of("codex").is_empty());
    for row in &read.rows {
        let account = row["account"].as_str().unwrap();
        assert_eq!(row, &selection_row(account, None, Some(refusal)));
    }
}

#[test]
fn ctx_accounts_keep_the_room_pin_beside_a_subagents_inherited_account() {
    let room = AccountRoom::new("");
    room.pin("claude", "work");
    let mut parent = AgentState::stub("claude", "parent", crate::agents::AgentStatus::Running);
    parent.login = Some("spare".parse().unwrap());

    let read = room.launch("claude", Some(&parent));
    assert_eq!(read.plan_account.as_deref(), Ok("spare"));
    assert_eq!(
        read.of("claude"),
        [
            &selection_row("claude@default", None, None),
            &selection_row("claude@spare", None, None),
            &selection_row("claude@work", Some("pinned"), None),
        ]
    );
}

#[test]
fn ctx_agents_exposes_list_json_rows_without_content_fields() {
    use std::sync::atomic::Ordering::Relaxed;

    let dir = tempfile::tempdir().unwrap();
    let project_root = dir.path().join("repo");
    let mw_dir = dir.path().join("mw");
    std::fs::create_dir_all(&project_root).unwrap();
    std::fs::create_dir_all(&mw_dir).unwrap();

    let workspace = dir_workspace(&project_root);
    let mut state = crate::StatePaths::for_project_root_under(&project_root, dir.path()).unwrap();
    state.ensure_dirs().unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, dir.path());
    runtime.ensure_dirs().unwrap();
    state.bind_runtime_checkpoint(&runtime);

    let machine = MachineConfig::default();
    let now = jiff::Timestamp::now();
    let scope = LaunchFactScope {
        runtime: &runtime,
        state: &state,
        workspace: &workspace,
        machine: &machine,
        room_accounts: no_selection(),
    };
    let base = SeatRequest::for_profile("claude");
    let ok_plan = |_: &SeatRequest| {
        Ok::<_, String>(ResolvedPlan {
            fields: plan_fields_with_posture(Some("ask"), "host"),
            handle: (),
        })
    };

    std::fs::write(
        mw_dir.join("empty_agents.js"),
        r#"
        export default function (req, ctx, next) {
            if (!Array.isArray(ctx.agents) || ctx.agents.length !== 0 || !Object.isFrozen(ctx.agents)) {
                throw new Error("expected empty frozen ctx.agents");
            }
            return next(req);
        }
        "#,
    )
    .unwrap();
    let empty_chain = Chain::load(&mw_dir, &["empty_agents".to_owned()]).unwrap();
    let mut empty_reader = LaunchFactReader::new(
        scope,
        project_root.clone(),
        now,
        Rc::new(RefCell::new(AttemptFactMemo::default())),
    );
    let empty_eval = empty_chain.evaluate(&base, &json!({}), &mut empty_reader, ok_plan);
    assert!(matches!(empty_eval.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(
        empty_eval.trace.facts,
        vec![FactKey::Property("agents".to_owned())]
    );

    let pane_id: crate::ids::PaneId = "tmux:%7".parse().unwrap();
    let mut pane_ref = crate::pane::PaneRef::from_id(pane_id.clone());
    pane_ref.session_name = workspace.session_name.clone();
    pane_ref.pane_pid = Some(std::process::id());
    pane_ref.title = Some("claude".to_owned());
    pane_ref.command = Some("claude".to_owned());
    pane_ref.cwd = Some(project_root.to_string_lossy().into_owned());
    let mut root_agent = crate::testkit::agent_state(
        "claude",
        "sess-live-root",
        now - jiff::SignedDuration::from_secs(45),
    );
    root_agent.name = Some("bright-fox".to_owned());
    root_agent.name_explicit = true;
    root_agent.profile = Some("coder".to_owned());
    root_agent.login = Some("work".parse().unwrap());
    root_agent.model = Some("claude-opus-4-6".to_owned());
    root_agent.effort = Some("high".to_owned());
    root_agent.team = Some("forge".to_owned());
    root_agent.role = Some("coder".to_owned());
    root_agent.mode = Some(crate::agents::PermissionMode::Auto);
    root_agent.status = crate::agents::AgentStatus::Running;
    root_agent.phase = crate::agents::TurnPhase::Acting;
    root_agent.worktree_path = Some(project_root.to_string_lossy().into_owned());
    root_agent.worktree_branch = Some("feat/mw-ctx".to_owned());
    root_agent.budget = Some("10/day".to_owned());
    root_agent.labels = ["heavy", "acct:work"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    root_agent.pane = Some(pane_ref.clone());
    root_agent.launch_warnings = vec!["secret warning".to_owned()];
    root_agent.background_shells = vec![crate::agents::BackgroundShell {
        id: "sh-1".to_owned(),
        command: Some("secret-cmd --token=xyz".to_owned()),
        description: Some("secret shell desc".to_owned()),
        started_at: now - jiff::SignedDuration::from_secs(10),
    }];
    root_agent.open_ask = Some(crate::agents::OpenAsk {
        id: "ask_0123456789abcdef".parse().unwrap(),
        kind: crate::agents::AskKind::Question,
        detail: Some("secret question text".to_owned()),
        native_key: None,
        granted_mode: None,
        since: now - jiff::SignedDuration::from_secs(15),
        extra_questions: 0,
        permission_tool: None,
        plan_excerpt: None,
    });
    root_agent.pending_waits = vec![crate::agents::state::PendingWait {
        name: "secret-wait".to_owned(),
        trigger: crate::agents::state::PendingWaitTrigger::Command {
            command: "secret-cmd --token=xyz".to_owned(),
            label: Some("secret wait label".to_owned()),
        },
        armed_at: Some(now - jiff::SignedDuration::from_secs(12)),
        class: crate::agents::state::PendingWaitClass::Sleeping,
    }];

    let child_pane_id: crate::ids::PaneId = "tmux:%8".parse().unwrap();
    let mut child_pane_ref = crate::pane::PaneRef::from_id(child_pane_id);
    child_pane_ref.session_name = workspace.session_name.clone();
    child_pane_ref.pane_pid = Some(std::process::id());
    child_pane_ref.title = Some("claude".to_owned());
    child_pane_ref.command = Some("claude".to_owned());
    child_pane_ref.cwd = Some(project_root.to_string_lossy().into_owned());
    let mut child_agent = crate::testkit::agent_state(
        "claude",
        "sess-live-child",
        now - jiff::SignedDuration::from_secs(10),
    );
    child_agent.parent_agent_id = Some(root_agent.agent_id.clone());
    child_agent.launch_depth = Some(1);
    child_agent.status = crate::agents::AgentStatus::Running;
    child_agent.pane = Some(child_pane_ref.clone());

    let other_lane_root = dir.path().join("other-lane");
    std::fs::create_dir_all(&other_lane_root).unwrap();
    let other_pane_id: crate::ids::PaneId = "tmux:%9".parse().unwrap();
    let mut other_pane_ref = crate::pane::PaneRef::from_id(other_pane_id);
    other_pane_ref.session_name = workspace.session_name.clone();
    other_pane_ref.pane_pid = Some(std::process::id());
    other_pane_ref.title = Some("codex".to_owned());
    other_pane_ref.command = Some("codex".to_owned());
    other_pane_ref.cwd = Some(other_lane_root.to_string_lossy().into_owned());
    let mut other_lane_agent = crate::testkit::agent_state(
        "codex",
        "sess-other-lane",
        now - jiff::SignedDuration::from_secs(20),
    );
    other_lane_agent.name = Some("quiet-owl".to_owned());
    other_lane_agent.name_explicit = true;
    other_lane_agent.status = crate::agents::AgentStatus::Idle;
    other_lane_agent.worktree_path = Some(other_lane_root.to_string_lossy().into_owned());
    other_lane_agent.pane = Some(other_pane_ref.clone());

    let mut ended_agent = crate::testkit::agent_state(
        "codex",
        "sess-ended",
        now - jiff::SignedDuration::from_secs(120),
    );
    ended_agent.ended_at = Some(now - jiff::SignedDuration::from_secs(60));

    let write_published = |agents: Vec<AgentState>| {
        let mut snap = crate::store::snapshot::SidebarSnapshot::build_with_agents(
            state.workspace_id.clone(),
            agents,
            now,
        )
        .with_project_root(Some(project_root.clone()));
        snap.reflects_log = Some(crate::store::event_log::LogExtent {
            generation: 0,
            offset: 0,
        });
        crate::disk::atomic::write_temp_then_rename(&state.latest_snapshot().unwrap(), &snap)
            .unwrap();
    };
    write_published(vec![
        root_agent.clone(),
        child_agent,
        other_lane_agent,
        ended_agent,
    ]);

    let frame = crate::sidebar::frame::assemble_frame(
        vec![pane_ref, child_pane_ref, other_pane_ref],
        crate::utils::time::unix_now_ms(),
        &workspace.session_name,
    );
    crate::disk::atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &frame).unwrap();

    std::fs::write(
        mw_dir.join("agents.js"),
        r#"
        export default function (req, ctx, next) {
            if (Object.keys(ctx).includes("agents") || JSON.stringify(ctx).includes("agents")) {
                throw new Error("agents must stay non-enumerable");
            }
            const rows = ctx.agents;
            if (!Array.isArray(rows) || !Object.isFrozen(rows)) {
                throw new Error("ctx.agents must be a frozen array");
            }
            if (rows.length !== 2) {
                throw new Error("expected 2 live top-level agents across lanes, got: " + JSON.stringify(rows));
            }
            const a = rows.find(row => row.name === "bright-fox");
            const other = rows.find(row => row.name === "quiet-owl");
            if (!a || !other || !Object.isFrozen(a) || !Object.isFrozen(other)) {
                throw new Error("missing frozen top-level agents: " + JSON.stringify(rows));
            }
            for (const forbidden of ["description", "background_shells", "ask", "pending_waits", "turn_error", "launch_warnings", "me", "sub_agents"]) {
                if (forbidden in a) throw new Error("forbidden field present: " + forbidden);
            }
            if (a.id !== "sess-live-root" || a.name !== "bright-fox" || a.name_explicit !== true
                || a.kind !== "claude" || a.account !== "work" || a.login !== "claude@work"
                || a.profile !== "coder" || a.model !== "claude-opus-4-6" || a.effort !== "high"
                || a.team !== "forge" || a.role !== "coder" || a.mode !== "auto"
                || a.status !== "running" || a.phase !== "acting"
                || a.live !== true || a.age !== 45
                || a.unread !== false || typeof a.attention_score !== "number" || a.attention_score <= 0) {
                throw new Error("unexpected agent values: " + JSON.stringify(a));
            }
            if (!Object.isFrozen(a.model_detail) || a.model_detail.id !== "claude-opus-4-6" || a.model_detail.effort !== "high") {
                throw new Error("unexpected model_detail: " + JSON.stringify(a.model_detail));
            }
            if (!Array.isArray(a.labels) || !Object.isFrozen(a.labels) || JSON.stringify(a.labels) !== JSON.stringify(["acct:work", "heavy"])) {
                throw new Error("expected frozen labels on bright-fox: " + JSON.stringify(a.labels));
            }
            if ("labels" in other) {
                throw new Error("unlabeled agent must omit labels field: " + JSON.stringify(other));
            }
            if (!Object.isFrozen(a.context) || a.context.compactions !== 0 || a.context.compacting !== false) {
                throw new Error("unexpected context: " + JSON.stringify(a.context));
            }
            if (!Object.isFrozen(a.stats) || typeof a.stats.tool_calls !== "object") {
                throw new Error("unexpected stats: " + JSON.stringify(a.stats));
            }
            if (!Object.isFrozen(a.timeline) || typeof a.timeline.last_seen !== "string" || typeof a.timeline.idle_since !== "string") {
                throw new Error("unexpected timeline: " + JSON.stringify(a.timeline));
            }
            if (!Object.isFrozen(a.placement) || a.placement.branch !== "feat/mw-ctx" || a.placement.pane !== "tmux:%7") {
                throw new Error("unexpected placement: " + JSON.stringify(a.placement));
            }
            if (!Object.isFrozen(a.budget) || a.budget.cap !== "$10.00/day" || a.budget.parked !== false) {
                throw new Error("unexpected budget: " + JSON.stringify(a.budget));
            }
            next(req);
            if (ctx.agents !== rows) throw new Error("ctx.agents identity changed across next");
            log(a.name + ":" + a.status);
            return next(req);
        }
        "#,
    )
    .unwrap();

    let loads_before = crate::testkit::WORK_COUNTERS
        .machine_config_loads
        .load(Relaxed);

    let chain = Chain::load(&mw_dir, &["agents".to_owned()]).unwrap();
    let attempt1_memo = Rc::new(RefCell::new(AttemptFactMemo::default()));
    let mut seat0_reader =
        LaunchFactReader::new(scope, project_root.clone(), now, Rc::clone(&attempt1_memo));
    let seat0 = chain.evaluate(&base, &json!({}), &mut seat0_reader, ok_plan);
    assert!(matches!(seat0.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(
        seat0.trace.facts,
        vec![FactKey::Property("agents".to_owned())]
    );
    assert_eq!(seat0.trace.logs[0].message, "bright-fox:running");

    let (_, ctx_agents_json) = seat0_reader
        .read(&FactKey::Property("agents".to_owned()))
        .unwrap();
    let mut snapshot_reader = crate::sidebar::consumer::PublishedSnapshotReader::new(
        runtime.clone(),
        workspace.session_name.clone(),
        None,
    );
    let expected_snapshot = snapshot_reader
        .read_with_config(&state, std::sync::Arc::new(machine.clone()))
        .unwrap();
    let expected_logins =
        crate::agents::RoomLoginSet::resolve(&state.workspace_record, None, &machine)
            .with_agents(&expected_snapshot.agents);
    let expected_demotion = crate::harness::auto_continue::park_demotion_for_logins(
        |_| false,
        None,
        &runtime,
        &machine.resume,
        &expected_logins,
        &expected_snapshot.agents,
        expected_snapshot
            .resume_outcomes
            .as_deref()
            .unwrap_or_default(),
        now,
    );
    let expected_addr = crate::address::AddressContext {
        channel: None,
        origin: crate::address::ChannelOrigin::Stamped,
    };
    let expected_rows = crate::address::selector::rows_in_scope(
        &expected_snapshot,
        None,
        crate::address::selector::LaneScope::Room,
        &crate::address::selector::Query::default(),
        &expected_demotion,
        &expected_addr,
        now,
    );
    let expected_row_refs: Vec<_> = expected_rows.iter().collect();
    let expected_report = crate::sidebar::enrich::agents::build_list_report(
        &expected_demotion,
        &expected_snapshot,
        &expected_row_refs,
        now,
        Some(&runtime),
        &[],
        &Default::default(),
        None,
    );
    let mut expected_list_json = serde_json::to_value(
        crate::sidebar::enrich::agents::AgentListJson::new(&expected_report).unwrap(),
    )
    .unwrap();
    let expected_entries = expected_list_json["agents"].as_array_mut().unwrap();
    for entry in expected_entries.iter_mut() {
        let obj = entry.as_object_mut().unwrap();
        for dropped in [
            "description",
            "background_shells",
            "ask",
            "pending_waits",
            "turn_error",
            "launch_warnings",
            "me",
        ] {
            assert!(
                obj.remove(dropped).is_some(),
                "expected {dropped} in list json"
            );
        }
    }
    assert_eq!(
        ctx_agents_json,
        serde_json::Value::Array(expected_entries.clone())
    );

    let mut updated_agent = root_agent;
    updated_agent.background_shells.clear();
    updated_agent.status = crate::agents::AgentStatus::Idle;
    write_published(vec![updated_agent]);

    let mut seat1_reader = LaunchFactReader::new(
        scope,
        project_root.join("other-checkout"),
        now,
        Rc::clone(&attempt1_memo),
    );
    let seat1 = chain.evaluate(&base, &json!({}), &mut seat1_reader, ok_plan);
    assert!(matches!(seat1.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(
        seat1.trace.logs[0].message, "bright-fox:running",
        "seat 1 in same attempt must reuse memoized ctx.agents"
    );

    std::fs::write(
        mw_dir.join("agents_retry.js"),
        r#"
        export default function (req, ctx, next) {
            log(ctx.agents[0].status);
            return next(req);
        }
        "#,
    )
    .unwrap();
    let retry_chain = Chain::load(&mw_dir, &["agents_retry".to_owned()]).unwrap();
    let mut retry_reader = LaunchFactReader::new(
        scope,
        project_root,
        now,
        Rc::new(RefCell::new(AttemptFactMemo::default())),
    );
    let retry = retry_chain.evaluate(&base, &json!({}), &mut retry_reader, ok_plan);
    assert!(matches!(retry.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(retry.trace.logs[0].message, "idle");
    assert_eq!(
        crate::testkit::WORK_COUNTERS
            .machine_config_loads
            .load(Relaxed)
            - loads_before,
        0
    );
}

#[test]
fn ctx_agents_returns_null_when_snapshot_is_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let project_root = dir.path().join("repo");
    let mw_dir = dir.path().join("mw");
    std::fs::create_dir_all(&project_root).unwrap();
    std::fs::create_dir_all(&mw_dir).unwrap();

    let workspace = dir_workspace(&project_root);
    let mut state = crate::StatePaths::for_project_root_under(&project_root, dir.path()).unwrap();
    state.ensure_dirs().unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, dir.path());
    runtime.ensure_dirs().unwrap();
    state.bind_runtime_checkpoint(&runtime);

    std::fs::create_dir_all(&state.events_log).unwrap();

    std::fs::write(
        mw_dir.join("unreadable_agents.js"),
        r#"
        export default function (req, ctx, next) {
            if (ctx.agents !== null) {
                throw new Error("expected null ctx.agents on unreadable snapshot, got: " + JSON.stringify(ctx.agents));
            }
            return next(req);
        }
        "#,
    )
    .unwrap();

    let machine = MachineConfig::default();
    let now = jiff::Timestamp::now();
    let scope = LaunchFactScope {
        runtime: &runtime,
        state: &state,
        workspace: &workspace,
        machine: &machine,
        room_accounts: no_selection(),
    };
    let chain = Chain::load(&mw_dir, &["unreadable_agents".to_owned()]).unwrap();
    let mut reader = LaunchFactReader::new(
        scope,
        project_root,
        now,
        Rc::new(RefCell::new(AttemptFactMemo::default())),
    );
    let base = SeatRequest::for_profile("claude");
    let eval = chain.evaluate(&base, &json!({}), &mut reader, |_| {
        Ok::<_, String>(ResolvedPlan {
            fields: plan_fields_with_posture(Some("ask"), "host"),
            handle: (),
        })
    });
    assert!(matches!(eval.outcome.unwrap(), EvalOutcome::Plan(_)));
    assert_eq!(
        eval.trace.facts,
        vec![FactKey::Property("agents".to_owned())]
    );
}

#[test]
fn reading_all_ctx_facts_writes_nothing_and_starts_nothing() {
    use std::sync::atomic::Ordering::Relaxed;

    crate::testkit::read_only::run_in_sandbox(
        "RIMZ_TEST_MW_CONTEXT_READ_ONLY",
        "launcher::middleware::tests::reading_all_ctx_facts_writes_nothing_and_starts_nothing",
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
            let mut state = crate::StatePaths::for_project_root(&project_root).unwrap();
            runtime.ensure_dirs().unwrap();
            state.ensure_dirs().unwrap();
            state.bind_runtime_checkpoint(&runtime);
            crate::workspace::record::write(
                &state,
                &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
            )
            .unwrap();

            let work_home = install_claude_home(&env.home, "claude-work");
            let mut config_toml = format!(
                "[accounts.claude.work]\nhome = {work_home:?}\nhistory = \"standalone\"\nbudget = \"25/day\"\n[accounts.use]\nclaude = \"work\"\n",
            );
            for source in ["billing", "broken", "corrupt", "never"] {
                config_toml.push_str(&format!(
                    "[middleware.data.{source}]\ncommand = [\"gh\", \"api\", \"{source}\"]\n"
                ));
            }
            let config_path = env.rimz_home.join("config.toml");
            std::fs::write(&config_path, &config_toml).unwrap();
            let machine =
                MachineConfig::parse_text(&config_path, &config_toml, &env.rimz_home).unwrap();

            let now = jiff::Timestamp::now();
            let now_ms = now.as_millisecond() as u64;
            let pr_cache = json!({
                "path_repos": { project_root.to_string_lossy().to_string(): "org/repo" },
                "repos": { "org/repo": { "ok": true, "refreshed_at_ms": now_ms } },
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
            let mut accounts = crate::agents::account::AccountsCache::default();
            accounts.logins.insert(
                claude_work.clone(),
                crate::agents::account::ProviderRecord {
                    ok: true,
                    probed_at_ms: now_ms,
                    login: Some(crate::agents::account::RecordedLogin::LoggedIn),
                    account: Some(crate::agents::AgentAccount {
                        plan: Some("max_5x".to_owned()),
                        plan_name: Some("Max 5x".to_owned()),
                        metered: Some(true),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            );
            crate::disk::atomic::write_temp_then_rename_cache(
                &runtime.shared_accounts_path(),
                &accounts,
            )
            .unwrap();

            crate::disk::atomic::write_temp_then_rename_cache(
                &crate::agents::account::RateLimitsCache::shared_path(&runtime),
                &crate::agents::account::RateLimitsCache {
                    entries: [(
                        claude_work.clone().into(),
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

            let mut credits = crate::agents::credits::CreditsCache::default();
            credits.logins.insert(
                claude_work.clone(),
                crate::agents::credits::ProviderCreditsEntry {
                    ok: true,
                    observed_at_ms: now_ms.saturating_sub(30_000),
                    extra_credits: Some(crate::agents::ExtraCredits::known(
                        Some(2.0),
                        Some(18.0),
                        Some(20.0),
                    )),
                    ..Default::default()
                },
            );
            crate::disk::atomic::write_temp_then_rename_cache(
                &runtime.shared_credits_path(),
                &credits,
            )
            .unwrap();

            let pane_id: crate::ids::PaneId = "tmux:%11".parse().unwrap();
            let mut pane_ref = crate::pane::PaneRef::from_id(pane_id.clone());
            pane_ref.session_name = workspace.session_name.clone();
            pane_ref.pane_pid = Some(std::process::id());
            pane_ref.title = Some("claude".to_owned());
            pane_ref.command = Some("claude".to_owned());
            pane_ref.cwd = Some(project_root.to_string_lossy().into_owned());
            let mut live_agent = crate::testkit::agent_state(
                "claude",
                "sess-sandbox-agent",
                now - jiff::SignedDuration::from_secs(30),
            );
            live_agent.name = Some("calm-lynx".to_owned());
            live_agent.name_explicit = true;
            live_agent.status = crate::agents::AgentStatus::Idle;
            live_agent.worktree_path = Some(project_root.to_string_lossy().into_owned());
            live_agent.pane = Some(pane_ref.clone());
            live_agent.labels = ["heavy"].into_iter().map(str::to_owned).collect();

            let reservations_dir = env.rimz_home.join("launch-reservations");
            std::fs::create_dir_all(&reservations_dir).unwrap();
            let live_reservation_path = reservations_dir.join("other-launch-seat.json");
            std::fs::write(
                &live_reservation_path,
                serde_json::to_vec(&json!({
                    "version": 1,
                    "seat_id": "other-launch-seat",
                    "workspace_id": workspace.workspace_id,
                    "owner": { "pid": std::process::id() },
                    "labels": ["heavy"],
                    "created_ms": now_ms,
                }))
                .unwrap(),
            )
            .unwrap();
            let dead_child = std::process::Command::new("/bin/true")
                .spawn()
                .expect("spawn /bin/true");
            let dead_pid = dead_child.id();
            let _ = dead_child.wait_with_output();
            let dead_reservation_path = reservations_dir.join("dead-launch-seat.json");
            std::fs::write(
                &dead_reservation_path,
                serde_json::to_vec(&json!({
                    "version": 1,
                    "seat_id": "dead-launch-seat",
                    "workspace_id": workspace.workspace_id,
                    "owner": { "pid": dead_pid },
                    "labels": ["heavy", "dead-only"],
                    "created_ms": now_ms,
                }))
                .unwrap(),
            )
            .unwrap();

            let mut snap = crate::store::snapshot::SidebarSnapshot::build_with_agents(
                state.workspace_id.clone(),
                vec![live_agent.clone()],
                now,
            )
            .with_project_root(Some(project_root.clone()));
            snap.reflects_log = Some(crate::store::event_log::LogExtent {
                generation: 0,
                offset: 0,
            });
            crate::disk::atomic::write_temp_then_rename(&state.latest_snapshot().unwrap(), &snap)
                .unwrap();

            let frame = crate::sidebar::frame::assemble_frame(
                vec![pane_ref],
                now_ms,
                &workspace.session_name,
            );
            crate::disk::atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &frame)
                .unwrap();

            let stale_wake_path = runtime.live_path("hibernate-resuming").join(format!(
                "{}.json",
                crate::store::sidecar::digest("pane", &pane_id.to_string())
            ));
            let stale_wake = json!({
                "kind": "claude",
                "agent_id": "sess-sandbox-agent",
                "pane_id": pane_id.to_string(),
                "requested_at": (now - jiff::SignedDuration::from_secs(600)).to_string(),
            });
            std::fs::create_dir_all(stale_wake_path.parent().unwrap()).unwrap();
            std::fs::write(
                &stale_wake_path,
                serde_json::to_string(&stale_wake).unwrap(),
            )
            .unwrap();

            let outage_dir = runtime.hook_drainer_outages_dir();
            std::fs::create_dir_all(&outage_dir).unwrap();
            let outage_record = json!({
                "v": 1,
                "agent_kind": "claude",
                "agent_name": "calm-lynx",
                "since_ms": now_ms.saturating_sub(15_000),
            });
            std::fs::write(
                outage_dir.join("99999"),
                serde_json::to_string(&outage_record).unwrap(),
            )
            .unwrap();

            let data_dir = env.rimz_home.join("cache/middleware-data");
            std::fs::create_dir_all(&data_dir).unwrap();
            for (source, read_at, value, error) in [
                (
                    "billing",
                    now - jiff::SignedDuration::from_secs(30),
                    json!({ "seats": 3 }),
                    None,
                ),
                (
                    "broken",
                    now - jiff::SignedDuration::from_hours(2),
                    json!(["v1"]),
                    Some("exited with status 3"),
                ),
            ] {
                std::fs::write(
                    data_dir.join(format!("{source}.json")),
                    serde_json::to_vec(&json!({
                        "v": 1,
                        "command": ["gh", "api", source],
                        "value": value,
                        "read_at": read_at.to_string(),
                        "last_attempt_at": now.to_string(),
                        "error": error,
                    }))
                    .unwrap(),
                )
                .unwrap();
            }
            std::fs::write(data_dir.join("corrupt.json"), b"{not json").unwrap();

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
                    const work = ctx.accounts.find(row => row.account === "claude@work");
                    if (!work || work.status !== "ready" || work.window_readings["5h"].remaining_percentage !== 75) {
                        throw new Error("unexpected ctx.accounts: " + JSON.stringify(work));
                    }
                    if (typeof work.agents !== "number" || work.agent_states === null || !Array.isArray(work.awake_agents)) {
                        throw new Error("ctx.accounts agent inventory unread: " + JSON.stringify(work));
                    }
                    if (ctx.agents.length !== 1 || ctx.agents[0].name !== "calm-lynx"
                        || ctx.agents[0].id !== "sess-sandbox-agent"
                        || ctx.agents[0].placement.pr === null
                        || ctx.agents[0].placement.pr.number !== 7
                        || ctx.agents[0].placement.pr.state !== "open"
                        || ctx.agents[0].placement.pr.ci !== "passing"
                        || "description" in ctx.agents[0] || "me" in ctx.agents[0]) {
                        throw new Error("unexpected ctx.agents: " + JSON.stringify(ctx.agents));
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
                    if (ctx.count("heavy") !== 2) throw new Error("bad count(heavy): " + ctx.count("heavy"));
                    if (ctx.count("dead-only") !== 0) throw new Error("dead-only reservation must not count");
                    if (ctx.count("absent") !== 0) throw new Error("absent label must read 0");
                    if (Object.keys(ctx.data).join(",") !== "billing,broken,corrupt,never") {
                        throw new Error("unexpected ctx.data keys: " + Object.keys(ctx.data));
                    }
                    const billing = ctx.data.billing;
                    if (billing.value.seats !== 3 || billing.ageMs !== 30000 || billing.error !== null) {
                        throw new Error("unexpected ctx.data.billing: " + JSON.stringify(billing));
                    }
                    const broken = ctx.data.broken;
                    if (broken.value[0] !== "v1" || broken.ageMs !== 7200000 || broken.error !== "exited with status 3") {
                        throw new Error("unexpected ctx.data.broken: " + JSON.stringify(broken));
                    }
                    const corrupt = ctx.data.corrupt;
                    if (corrupt.value !== null || corrupt.readAt !== null || !corrupt.error.startsWith("cache unreadable: ")) {
                        throw new Error("unexpected ctx.data.corrupt: " + JSON.stringify(corrupt));
                    }
                    const never = ctx.data.never;
                    if (never.value !== null || never.ageMs !== null || never.error !== "not refreshed yet") {
                        throw new Error("unexpected ctx.data.never: " + JSON.stringify(never));
                    }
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
                    env.rimz_home.as_path(),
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

                let origin =
                    LaunchOriginContext::resolve(Starter::Human, None, None, None, false, false);
                let input = build_launch_ctx_input(
                    &chain,
                    LaunchCtxParams {
                        origin: &origin,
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
                            room_accounts: no_selection(),
                        },
                        fact_memo: None,
                        now,
                        context_override: None,
                        exclude_launch: None,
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
                    .result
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
                        room_accounts: no_selection(),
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
                        .outcome
                        .unwrap(),
                    EvalOutcome::Plan(_)
                ));

                assert!(
                    stale_wake_path.exists(),
                    "reading ctx.agents must leave stale hibernate wake marker in place"
                );
                assert!(
                    dead_reservation_path.exists(),
                    "reading ctx.count must leave dead-owner reservation in place"
                );
                assert!(
                    !crate::disk::paths::loop_throttle_queue_lock().exists(),
                    "reading ctx.count must not create loops/throttle.lock"
                );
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

#[test]
fn machine_log_records_every_trigger_outcome_skips_quiet_accept_and_unchanged_refusal_and_caps_size()
 {
    use crate::harness::middleware::{
        LogEntry, NextCallTrace, SourceLocation, TraceMiddleware, TraceOutcome, TracePlan,
    };

    let dir = tempfile::tempdir().unwrap();
    let log_file = dir.path().join("middleware.log.jsonl");
    let project_root = dir.path().join("repo");
    let workspace_id = crate::ids::WorkspaceId::from_project_root(&project_root);
    let at = jiff::Timestamp::from_millisecond(1_760_000_000_000).unwrap();
    let mw_file = dir.path().join("policy.js");

    let mut logger =
        AttemptMiddlewareLogger::new(workspace_id.clone(), project_root.clone(), "typed", None)
            .with_path(log_file.clone());

    let read_records = || -> Vec<MiddlewareLogRecord> {
        let Ok(raw) = std::fs::read_to_string(&log_file) else {
            return Vec::new();
        };
        raw.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<MiddlewareLogRecord>(line).unwrap())
            .collect()
    };

    let base_chain = vec![TraceMiddleware {
        stem: "policy".to_owned(),
        file: mw_file.clone(),
    }];
    let sample_plan = || {
        Box::new(TracePlan {
            request: SeatRequest::for_profile("claude"),
            fields: plan_fields_with_posture(Some("ask"), "host"),
            notes: vec!["rerouted".to_owned()],
            labels: Default::default(),
            limits: Vec::new(),
        })
    };

    let quiet_accept = EvalTrace {
        chain: base_chain.clone(),
        next_calls: Vec::new(),
        result: TraceOutcome::Plan {
            plan: sample_plan(),
        },
        logs: Vec::new(),
        facts: Vec::new(),
    };
    logger.record_accepted(
        &[SeatTraceEntry {
            seat: "claude".to_owned(),
            trace: quiet_accept.clone(),
        }],
        at,
    );
    assert!(read_records().is_empty());

    let logged_accept = EvalTrace {
        chain: base_chain.clone(),
        next_calls: Vec::new(),
        result: TraceOutcome::Plan {
            plan: sample_plan(),
        },
        logs: vec![LogEntry {
            stem: "policy".to_owned(),
            file: mw_file.clone(),
            message: "routed to spare".to_owned(),
            next_call: None,
            returned: true,
        }],
        facts: vec![FactKey::Property("accounts".to_owned())],
    };
    let logged_accept_entry = [SeatTraceEntry {
        seat: "claude".to_owned(),
        trace: logged_accept.clone(),
    }];
    logger.record_accepted(&logged_accept_entry, at);
    assert_eq!(read_records().len(), 1);
    logger.record_accepted(&logged_accept_entry, at);
    assert_eq!(
        read_records().len(),
        1,
        "consecutive accepted attempts must be deduped"
    );
    assert!(matches!(
        read_records()[0].trace.as_ref().unwrap().result,
        TraceOutcome::Plan { .. }
    ));
    assert!(read_records()[0].load_error.is_none());
    assert_eq!(read_records()[0].seat.as_deref(), Some("claude"));

    let reject_trace = EvalTrace {
        chain: base_chain.clone(),
        next_calls: Vec::new(),
        result: TraceOutcome::Reject {
            stem: "policy".to_owned(),
            file: mw_file.clone(),
            reason: "denied".to_owned(),
            fixes: vec!["use safe".to_owned()],
        },
        logs: Vec::new(),
        facts: Vec::new(),
    };
    logger.record_traces(
        &[SeatTraceEntry {
            seat: "claude".to_owned(),
            trace: reject_trace,
        }],
        at,
    );
    assert_eq!(read_records().len(), 2);
    assert!(matches!(
        &read_records()[1].trace.as_ref().unwrap().result,
        TraceOutcome::Reject { reason, fixes, .. }
            if reason == "denied" && fixes == &vec!["use safe".to_owned()]
    ));

    let hold_trace = EvalTrace {
        chain: base_chain.clone(),
        next_calls: Vec::new(),
        result: TraceOutcome::Hold {
            stem: "policy".to_owned(),
            file: mw_file.clone(),
            reason: "window closed".to_owned(),
            key: "maint".to_owned(),
        },
        logs: Vec::new(),
        facts: Vec::new(),
    };
    let hold_entries = vec![
        SeatTraceEntry {
            seat: "lead".to_owned(),
            trace: EvalTrace {
                chain: base_chain.clone(),
                next_calls: Vec::new(),
                result: TraceOutcome::Plan {
                    plan: sample_plan(),
                },
                logs: vec![LogEntry {
                    stem: "policy".to_owned(),
                    file: mw_file.clone(),
                    message: "lead ok".to_owned(),
                    next_call: None,
                    returned: true,
                }],
                facts: Vec::new(),
            },
        },
        SeatTraceEntry {
            seat: "worker".to_owned(),
            trace: hold_trace.clone(),
        },
    ];
    let hold_key = MiddlewareHoldKey {
        reason: format!(
            "middleware {} held worker: window closed",
            mw_file.display()
        ),
        key: "maint".to_owned(),
    };
    logger.record_hold(&hold_entries, hold_key.clone(), at);
    assert_eq!(read_records().len(), 4);
    logger.record_hold(&hold_entries, hold_key, at);
    assert_eq!(read_records().len(), 4);
    let changed_hold_key = MiddlewareHoldKey {
        reason: format!("middleware {} held worker: still closed", mw_file.display()),
        key: "maint".to_owned(),
    };
    logger.record_hold(&hold_entries, changed_hold_key.clone(), at);
    assert_eq!(read_records().len(), 6);
    logger.record_accepted(&logged_accept_entry, at);
    assert_eq!(
        read_records().len(),
        7,
        "intervening hold must reset accepted dedupe"
    );
    logger.record_accepted(&logged_accept_entry, at);
    assert_eq!(read_records().len(), 7);
    logger.record_hold(&hold_entries, changed_hold_key, at);
    assert_eq!(
        read_records().len(),
        9,
        "intervening accepted attempt must reset hold dedupe"
    );

    let unchanged_refusal = EvalTrace {
        chain: base_chain.clone(),
        next_calls: Vec::new(),
        result: TraceOutcome::Refusal {
            message: "unknown profile".to_owned(),
            request: SeatRequest::for_profile("missing"),
            changes: Vec::new(),
        },
        logs: Vec::new(),
        facts: Vec::new(),
    };
    logger.record_traces(
        &[SeatTraceEntry {
            seat: "missing".to_owned(),
            trace: unchanged_refusal,
        }],
        at,
    );
    assert_eq!(read_records().len(), 9);

    let unchanged_refusal_with_log = EvalTrace {
        chain: base_chain.clone(),
        next_calls: Vec::new(),
        result: TraceOutcome::Refusal {
            message: "unknown profile".to_owned(),
            request: SeatRequest::for_profile("missing"),
            changes: Vec::new(),
        },
        logs: vec![LogEntry {
            stem: "policy".to_owned(),
            file: mw_file.clone(),
            message: "passed through".to_owned(),
            next_call: None,
            returned: false,
        }],
        facts: Vec::new(),
    };
    logger.record_traces(
        &[SeatTraceEntry {
            seat: "missing".to_owned(),
            trace: unchanged_refusal_with_log,
        }],
        at,
    );
    assert_eq!(read_records().len(), 10);

    let changed_refusal = EvalTrace {
        chain: base_chain.clone(),
        next_calls: Vec::new(),
        result: TraceOutcome::Refusal {
            message: "unknown rewritten".to_owned(),
            request: SeatRequest::for_profile("rewritten"),
            changes: vec![MiddlewareChange {
                stem: "policy".to_owned(),
                file: mw_file.clone(),
                fields: vec![RequestField::Profile],
            }],
        },
        logs: Vec::new(),
        facts: Vec::new(),
    };
    logger.record_traces(
        &[SeatTraceEntry {
            seat: "claude".to_owned(),
            trace: changed_refusal,
        }],
        at,
    );
    assert_eq!(read_records().len(), 11);
    assert!(matches!(
        &read_records()[10].trace.as_ref().unwrap().result,
        TraceOutcome::Refusal { changes, .. } if changes.len() == 1
    ));

    let fault_trace = EvalTrace {
        chain: base_chain.clone(),
        next_calls: Vec::new(),
        result: TraceOutcome::Fault {
            stem: Some("policy".to_owned()),
            file: mw_file.clone(),
            location: Some(SourceLocation {
                file: mw_file.display().to_string(),
                line: 7,
            }),
            message: "boom".to_owned(),
        },
        logs: vec![LogEntry {
            stem: "policy".to_owned(),
            file: mw_file.clone(),
            message: "before boom".to_owned(),
            next_call: None,
            returned: false,
        }],
        facts: vec![FactKey::Property("machine".to_owned())],
    };
    logger.record_traces(
        &[SeatTraceEntry {
            seat: "claude".to_owned(),
            trace: fault_trace,
        }],
        at,
    );
    assert_eq!(read_records().len(), 12);
    assert!(matches!(
        &read_records()[11].trace.as_ref().unwrap().result,
        TraceOutcome::Fault { message, .. } if message == "boom"
    ));

    let load_err = ChainError {
        stem: Some("missing".to_owned()),
        file: dir.path().join("missing.js"),
        location: None,
        message: "file not found".to_owned(),
    };
    logger.record_load_error(&load_err, at);
    let all = read_records();
    assert_eq!(all.len(), 13);
    assert_eq!(all[12].seat, None);
    assert_eq!(all[12].trace, None);
    assert_eq!(all[12].load_error.as_ref(), Some(&load_err));

    let wide = "é".repeat(5_000);
    let oversized = MiddlewareLogRecord {
        at,
        workspace_id: workspace_id.clone(),
        project_root: project_root.clone(),
        origin: "typed".to_owned(),
        seat: Some("claude".to_owned()),
        trace: Some(EvalTrace {
            chain: base_chain,
            next_calls: (1..=100)
                .map(|id| NextCallTrace {
                    id,
                    parent: None,
                    stem: "policy".to_owned(),
                    file: mw_file.clone(),
                    request: SeatRequest::for_profile("claude"),
                    outcome: TraceOutcome::Plan {
                        plan: Box::new(TracePlan {
                            request: SeatRequest::for_profile("claude"),
                            fields: plan_fields_with_posture(Some("ask"), "host"),
                            notes: (0..64).map(|n| format!("note-{n}-{wide}")).collect(),
                            labels: Default::default(),
                            limits: Vec::new(),
                        }),
                    },
                    returned: id == 100,
                })
                .collect(),
            result: TraceOutcome::Reject {
                stem: "policy".to_owned(),
                file: mw_file.clone(),
                reason: wide.clone(),
                fixes: (0..100).map(|idx| format!("fix-{idx}-{wide}")).collect(),
            },
            logs: (0..200)
                .map(|idx| LogEntry {
                    stem: "policy".to_owned(),
                    file: mw_file.clone(),
                    message: format!("log-{idx}-{wide}"),
                    next_call: None,
                    returned: false,
                })
                .collect(),
            facts: (0..200)
                .map(|idx| FactKey::Reading {
                    key: format!("window.span_{idx}.left"),
                    provider: Some("claude".to_owned()),
                    account: Some("default".to_owned()),
                })
                .collect(),
        }),
        load_error: None,
        truncated: false,
    };
    let bounded = capped_record(&oversized);
    assert!(bounded.truncated);
    assert!(matches!(
        &bounded
            .trace
            .as_ref()
            .expect("size cap keeps trace.result")
            .result,
        TraceOutcome::Reject { stem, .. } if stem == "policy"
    ));
    let wire = serde_json::to_string(&bounded).unwrap();
    assert!(
        wire.len() <= 64 * 1024,
        "capped record must fit within 64 KiB, got {} bytes",
        wire.len()
    );
    let decoded: MiddlewareLogRecord = serde_json::from_str(&wire).unwrap();
    assert_eq!(decoded, bounded);

    let huge_model = "x".repeat(70_000);
    let mut huge_req = SeatRequest::for_profile("claude");
    huge_req.model = Some(huge_model.clone());
    let oversized_refusal = MiddlewareLogRecord {
        at,
        workspace_id: workspace_id.clone(),
        project_root: project_root.clone(),
        origin: "typed".to_owned(),
        seat: Some("claude".to_owned()),
        trace: Some(EvalTrace {
            chain: vec![TraceMiddleware {
                stem: "policy".to_owned(),
                file: mw_file.clone(),
            }],
            next_calls: vec![NextCallTrace {
                id: 1,
                parent: None,
                stem: "policy".to_owned(),
                file: mw_file.clone(),
                request: huge_req.clone(),
                outcome: TraceOutcome::Refusal {
                    message: "unknown model".to_owned(),
                    request: huge_req.clone(),
                    changes: vec![MiddlewareChange {
                        stem: "policy".to_owned(),
                        file: mw_file.clone(),
                        fields: vec![RequestField::Model],
                    }],
                },
                returned: false,
            }],
            result: TraceOutcome::Refusal {
                message: "unknown model".to_owned(),
                request: huge_req.clone(),
                changes: vec![MiddlewareChange {
                    stem: "policy".to_owned(),
                    file: mw_file.clone(),
                    fields: vec![RequestField::Model],
                }],
            },
            logs: Vec::new(),
            facts: Vec::new(),
        }),
        load_error: None,
        truncated: false,
    };
    let bounded_refusal = capped_record(&oversized_refusal);
    assert!(bounded_refusal.truncated);
    let refusal_wire = serde_json::to_string(&bounded_refusal).unwrap();
    assert!(
        refusal_wire.len() <= 64 * 1024,
        "capped refusal with 70 KB model must fit within 64 KiB, got {} bytes",
        refusal_wire.len()
    );
    assert_eq!(
        serde_json::from_str::<MiddlewareLogRecord>(&refusal_wire).unwrap(),
        bounded_refusal
    );

    let mut huge_plan_fields = plan_fields_with_posture(Some("ask"), "host");
    huge_plan_fields.model = Some(huge_model.clone());
    let oversized_plan = MiddlewareLogRecord {
        at,
        workspace_id,
        project_root,
        origin: "typed".to_owned(),
        seat: Some("claude".to_owned()),
        trace: Some(EvalTrace {
            chain: vec![TraceMiddleware {
                stem: "policy".to_owned(),
                file: mw_file,
            }],
            next_calls: Vec::new(),
            result: TraceOutcome::Plan {
                plan: Box::new(TracePlan {
                    request: huge_req,
                    fields: huge_plan_fields,
                    notes: Vec::new(),
                    labels: Default::default(),
                    limits: Vec::new(),
                }),
            },
            logs: Vec::new(),
            facts: Vec::new(),
        }),
        load_error: None,
        truncated: false,
    };
    let bounded_plan = capped_record(&oversized_plan);
    assert!(bounded_plan.truncated);
    let plan_wire = serde_json::to_string(&bounded_plan).unwrap();
    assert!(
        plan_wire.len() <= 64 * 1024,
        "capped plan with 70 KB model must fit within 64 KiB, got {} bytes",
        plan_wire.len()
    );
    assert_eq!(
        serde_json::from_str::<MiddlewareLogRecord>(&plan_wire).unwrap(),
        bounded_plan
    );
}

#[test]
fn context_override_parse_validates_keys_now_and_readings() {
    let parse_obj = |raw: &str| {
        let map: serde_json::Map<String, Value> = serde_json::from_str(raw).unwrap();
        ContextOverride::parse(&map)
    };

    let err = parse_obj(r#"{"bogus": 1}"#).unwrap_err();
    assert!(err.contains("bogus"), "unexpected error: {err}");
    for valid in [
        "origin", "loop", "workflow", "caller", "launch", "seat", "now", "accounts", "agents",
        "machine", "reading", "counts",
    ] {
        assert!(err.contains(valid), "missing valid key `{valid}` in: {err}");
    }

    assert!(parse_obj(r#"{"now": 123}"#).is_err());
    assert!(parse_obj(r#"{"now": "not-a-timestamp"}"#).is_err());
    assert!(parse_obj(r#"{"reading": "bad"}"#).is_err());
    assert!(parse_obj(r#"{"reading": {"unknown.key": "1"}}"#).is_err());
    assert!(parse_obj(r#"{"reading": {"ci[main]": 1}}"#).is_err());
    assert!(parse_obj(r#"{"reading": {"ci[main]": {"claude": "passed"}}}"#).is_err());
    assert!(parse_obj(r#"{"reading": {"ci[main]": "passed", "ci [main]": "failed"}}"#).is_err());
    assert!(parse_obj(r#"{"reading": {"window.5h.left": 10}}"#).is_err());
    assert!(parse_obj(r#"{"reading": {"window.5h.left": {"nope": "10"}}}"#).is_err());
    assert!(parse_obj(r#"{"reading": {"window.5h.left": {"claude@bad name": "10"}}}"#).is_err());
    assert!(parse_obj(r#"{"reading": {"window.5h.left": {"claude": 10}}}"#).is_err());

    let too_long_count = format!(r#"{{"counts": {{{:?}: 1}}}}"#, "a".repeat(129));
    for bad_counts in [
        r#"{"counts": "bad"}"#,
        r#"{"counts": [1]}"#,
        r#"{"counts": {"": 1}}"#,
        r#"{"counts": {"bad\nkey": 1}}"#,
        too_long_count.as_str(),
        r#"{"counts": {"heavy": -1}}"#,
        r#"{"counts": {"heavy": 1.5}}"#,
        r#"{"counts": {"heavy": 1.0}}"#,
        r#"{"counts": {"heavy": "2"}}"#,
        r#"{"counts": {"heavy": null}}"#,
        r#"{"counts": {"heavy": true}}"#,
        r#"{"counts": {"heavy": {}}}"#,
        r#"{"counts": {"heavy": []}}"#,
    ] {
        assert!(
            parse_obj(bad_counts).is_err(),
            "expected invalid counts override to fail: {bad_counts}"
        );
    }

    let parsed = parse_obj(
        r#"{
            "origin": "loop",
            "launch": { "cwd": "/tmp/custom" },
            "now": "2026-06-01T12:00:00Z",
            "accounts": [],
            "machine": { "pressure": { "cpu": { "avg10": 95 } } },
            "reading": {
                "ci [main]": "passed",
                "pr": null,
                "window.5h.left": { "claude": "12", "claude@work": "80" },
                "window.7d.left": "45"
            },
            "counts": {
                "heavy": 0,
                "acct:work": 3,
                " spaced ": 1
            }
        }"#,
    )
    .expect("valid context override must parse");
    assert_eq!(
        parsed.now(),
        Some("2026-06-01T12:00:00Z".parse::<jiff::Timestamp>().unwrap())
    );
}

#[test]
fn context_override_parses_data_sources_and_refuses_bad_names_shapes_and_fields() {
    let parse_obj = |raw: &str| {
        let map: serde_json::Map<String, Value> = serde_json::from_str(raw).unwrap();
        ContextOverride::parse(&map)
    };

    let unknown = parse_obj(r#"{"bogus": 1}"#).unwrap_err();
    assert!(unknown.contains("data"), "unexpected error: {unknown}");

    for (raw, needle) in [
        (
            r#"{"data": "billing"}"#,
            "context `data` must be a JSON object",
        ),
        (
            r#"{"data": {"Billing": {}}}"#,
            "must start with a lowercase letter",
        ),
        (
            r#"{"data": {"bill.ing": {}}}"#,
            "must start with a lowercase letter",
        ),
        (
            r#"{"data": {"billing": null}}"#,
            "context data `billing` must be an object",
        ),
        (
            r#"{"data": {"billing": [1]}}"#,
            "context data `billing` must be an object",
        ),
        (
            r#"{"data": {"billing": {"value": 1, "age": 5}}}"#,
            "unknown field `age` in context data `billing`; valid fields are: value, readAt, ageMs, error",
        ),
        (
            r#"{"data": {"billing": {"readAt": "yesterday"}}}"#,
            "context data `billing` field `readAt` must be an RFC 3339 timestamp string",
        ),
        (
            r#"{"data": {"billing": {"readAt": 5}}}"#,
            "context data `billing` field `readAt` must be an RFC 3339 timestamp string",
        ),
        (
            r#"{"data": {"billing": {"ageMs": -1}}}"#,
            "context data `billing` field `ageMs` must be a non-negative integer",
        ),
        (
            r#"{"data": {"billing": {"ageMs": 1.5}}}"#,
            "context data `billing` field `ageMs` must be a non-negative integer",
        ),
        (
            r#"{"data": {"billing": {"error": 3}}}"#,
            "context data `billing` field `error` must be a string",
        ),
    ] {
        let err = parse_obj(raw).expect_err(raw);
        assert!(err.contains(needle), "{raw}: {err}");
    }

    let parsed = parse_obj(
        r#"{"data": {
            "billing": {"value": {"seats": 3}},
            "deploys": {"value": null, "readAt": null, "ageMs": null, "error": "boom"},
            "empty": {}
        }}"#,
    )
    .expect("valid data override must parse");
    assert_eq!(parsed.now(), None);
}

#[test]
fn launch_fact_reader_reads_data_sources_once_per_attempt_against_ctx_now_and_overrides_win() {
    crate::testkit::read_only::run_in_sandbox(
        "RIMZ_TEST_MW_DATA_READER",
        "launcher::middleware::tests::launch_fact_reader_reads_data_sources_once_per_attempt_against_ctx_now_and_overrides_win",
        |_| launch_fact_reader_reads_data_sources_in_the_sandbox(),
    );
}

fn launch_fact_reader_reads_data_sources_in_the_sandbox() {
    use crate::config::MiddlewareDataSource;

    let dir = tempfile::tempdir().unwrap();
    let project_root = dir.path().join("repo");
    std::fs::create_dir_all(&project_root).unwrap();
    let workspace = dir_workspace(&project_root);
    let state = crate::StatePaths::for_project_root_under(&project_root, dir.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, dir.path());
    let mut machine = MachineConfig::default();
    for name in ["billing", "deploys", "future", "never"] {
        machine.middleware.data.insert(
            name.to_owned(),
            MiddlewareDataSource {
                command: vec!["probe".to_owned(), name.to_owned()],
                every: Duration::from_secs(300),
                timeout: Duration::from_secs(10),
            },
        );
    }
    let now = jiff::Timestamp::from_second(2_000_000_000).unwrap();
    let cache = crate::disk::paths::middleware_data_dir();
    std::fs::create_dir_all(&cache).unwrap();
    let write_record =
        |name: &str, read_at: Option<jiff::Timestamp>, value: Value, error: Option<&str>| {
            std::fs::write(
                cache.join(format!("{name}.json")),
                serde_json::to_vec(&json!({
                    "v": 1,
                    "command": ["probe", name],
                    "value": value,
                    "read_at": read_at.map(|at| at.to_string()),
                    "last_attempt_at": now.to_string(),
                    "error": error,
                }))
                .unwrap(),
            )
            .unwrap();
        };
    let billing_at = now - jiff::SignedDuration::from_secs(90);
    let deploys_at = now - jiff::SignedDuration::from_hours(2);
    write_record("billing", Some(billing_at), json!({ "seats": 3 }), None);
    write_record(
        "deploys",
        Some(deploys_at),
        json!(["v1"]),
        Some("exited with status 3"),
    );
    write_record(
        "future",
        Some(now + jiff::SignedDuration::from_secs(5)),
        json!(1),
        None,
    );

    let scope = LaunchFactScope {
        runtime: &runtime,
        state: &state,
        workspace: &workspace,
        machine: &machine,
        room_accounts: no_selection(),
    };
    let key = |name: &str, error: Option<&str>| FactKey::Data {
        name: name.to_owned(),
        error: error.map(str::to_owned),
    };
    let read =
        |reader: &mut LaunchFactReader<'_>, name: &str| reader.read(&key(name, None)).unwrap();
    let memo = Rc::new(RefCell::new(AttemptFactMemo::default()));
    let mut reader = LaunchFactReader::new(scope, project_root.clone(), now, Rc::clone(&memo));
    assert_eq!(
        reader.data_sources(),
        vec!["billing", "deploys", "future", "never"]
    );
    assert_eq!(
        read(&mut reader, "billing"),
        (
            key("billing", None),
            json!({ "value": { "seats": 3 }, "readAt": billing_at.to_string(), "ageMs": 90_000, "error": null })
        )
    );
    assert_eq!(
        read(&mut reader, "deploys"),
        (
            key("deploys", Some("exited with status 3")),
            json!({ "value": ["v1"], "readAt": deploys_at.to_string(), "ageMs": 7_200_000, "error": "exited with status 3" })
        )
    );
    assert_eq!(read(&mut reader, "future").1["ageMs"], json!(0));
    assert_eq!(
        read(&mut reader, "never"),
        (
            key("never", Some("not refreshed yet")),
            json!({ "value": null, "readAt": null, "ageMs": null, "error": "not refreshed yet" })
        )
    );

    write_record("billing", Some(now), json!({ "seats": 9 }), None);
    std::fs::write(cache.join("never.json"), b"{not json").unwrap();
    let mut sibling = LaunchFactReader::new(scope, project_root.clone(), now, Rc::clone(&memo));
    assert_eq!(
        read(&mut sibling, "billing").1["value"],
        json!({ "seats": 3 }),
        "a sibling seat of the same attempt sees the attempt's snapshot"
    );
    let mut next_attempt = LaunchFactReader::new(
        scope,
        project_root.clone(),
        now,
        Rc::new(RefCell::new(AttemptFactMemo::default())),
    );
    assert_eq!(
        read(&mut next_attempt, "billing").1["value"],
        json!({ "seats": 9 })
    );
    let (corrupt_key, corrupt) = read(&mut next_attempt, "never");
    let FactKey::Data {
        error: Some(corrupt_error),
        ..
    } = corrupt_key
    else {
        panic!("a corrupt record reads with an error: {corrupt_key:?}");
    };
    assert!(
        corrupt_error.starts_with("cache unreadable: "),
        "{corrupt_error}"
    );
    assert_eq!(corrupt["error"], json!(corrupt_error));
    assert_eq!(corrupt["value"], Value::Null);
    assert!(next_attempt.read(&key("typo", None)).is_err());

    let override_map: serde_json::Map<String, Value> = serde_json::from_value(json!({
        "data": {
            "billing": { "value": { "seats": 1 } },
            "extra": { "error": "boom" },
            "aged": { "value": 2, "ageMs": 5_000 },
            "dated": { "value": 3, "readAt": (now - jiff::SignedDuration::from_secs(60)).to_string() },
            "given": { "value": 4, "readAt": (now - jiff::SignedDuration::from_secs(60)).to_string(), "ageMs": 7 },
            "ahead": { "value": 5, "readAt": (now + jiff::SignedDuration::from_secs(60)).to_string() },
        }
    }))
    .unwrap();
    let overrides = ContextOverride::parse(&override_map).unwrap();
    let mut overridden = LaunchFactReader::new(
        scope,
        project_root,
        now,
        Rc::new(RefCell::new(AttemptFactMemo::default())),
    )
    .with_overrides(Some(&overrides));
    assert_eq!(
        overridden.data_sources(),
        vec![
            "aged", "ahead", "billing", "dated", "deploys", "extra", "future", "given", "never"
        ]
    );
    assert_eq!(
        read(&mut overridden, "billing"),
        (
            key("billing", None),
            json!({ "value": { "seats": 1 }, "readAt": now.to_string(), "ageMs": 0, "error": null })
        )
    );
    assert_eq!(
        read(&mut overridden, "extra"),
        (
            key("extra", Some("boom")),
            json!({ "value": null, "readAt": null, "ageMs": null, "error": "boom" })
        )
    );
    assert_eq!(
        read(&mut overridden, "aged").1,
        json!({ "value": 2, "readAt": (now - jiff::SignedDuration::from_secs(5)).to_string(), "ageMs": 5_000, "error": null })
    );
    assert_eq!(read(&mut overridden, "dated").1["ageMs"], json!(60_000));
    assert_eq!(read(&mut overridden, "given").1["ageMs"], json!(7));
    assert_eq!(read(&mut overridden, "ahead").1["ageMs"], json!(0));
    assert_eq!(
        read(&mut overridden, "deploys").1["error"],
        json!("exited with status 3"),
        "a source the override does not name still reads its cache"
    );
}

#[test]
fn ctx_count_memoizes_census_per_attempt_adds_earlier_seats_and_applies_overrides() {
    struct FakeCountHost {
        counts: Rc<RefCell<BTreeMap<String, usize>>>,
        calls: Rc<std::cell::Cell<usize>>,
        seen_excludes: Rc<RefCell<Vec<Option<crate::ids::AgentSessionId>>>>,
    }

    impl MachineHost for FakeCountHost {
        fn pressure(
            &self,
            _resource: crate::proc::pressure::Resource,
        ) -> Option<crate::proc::pressure::Pressure> {
            None
        }

        fn memory_available_bytes(&self) -> Option<u64> {
            None
        }

        fn disk_free_bytes(&self, _checkout: &Path) -> Option<u64> {
            None
        }

        fn label_census(
            &self,
            exclude_launch: Option<&crate::ids::AgentSessionId>,
        ) -> crate::harness::throttle::LabelCensus {
            self.calls.set(self.calls.get() + 1);
            self.seen_excludes
                .borrow_mut()
                .push(exclude_launch.cloned());
            crate::harness::throttle::LabelCensus::from_counts(self.counts.borrow().clone())
        }
    }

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
    let scope = LaunchFactScope {
        runtime: &runtime,
        state: &state,
        workspace: &workspace,
        machine: &machine,
        room_accounts: no_selection(),
    };
    let origin = LaunchOriginContext::resolve(Starter::Human, None, None, None, false, false);

    std::fs::write(
        mw_dir.join("pass.js"),
        "export default (req, _ctx, next) => next(req);\n",
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("count_and_tag.js"),
        r#"
        export default function (req, ctx, next) {
            const h1 = ctx.count("heavy");
            const h2 = ctx.count("heavy");
            const w = ctx.count("acct:work");
            const m = ctx.count("missing");
            if (h1 !== h2) throw new Error(`inconsistent heavy: ${h1} vs ${h2}`);
            log(`heavy=${h1} work=${w} missing=${m}`);
            let plan = next(req);
            plan = label(plan, "heavy");
            if (ctx.seat.index === 1) {
                plan = label(plan, "acct:work");
            }
            return plan;
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("only_heavy.js"),
        r#"
        export default function (req, ctx, next) {
            log(`heavy=${ctx.count("heavy")}`);
            return label(next(req), "heavy");
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        mw_dir.join("heavy_then_work.js"),
        r#"
        export default function (req, ctx, next) {
            log(`heavy=${ctx.count("heavy")} work=${ctx.count("acct:work")}`);
            return next(req);
        }
        "#,
    )
    .unwrap();

    let pass_chain = Chain::load(&mw_dir, &["pass".to_owned()]).unwrap();
    let tag_chain = Chain::load(&mw_dir, &["count_and_tag".to_owned()]).unwrap();
    let only_heavy_chain = Chain::load(&mw_dir, &["only_heavy".to_owned()]).unwrap();
    let heavy_then_work_chain = Chain::load(&mw_dir, &["heavy_then_work".to_owned()]).unwrap();

    let counts = Rc::new(RefCell::new(BTreeMap::from([
        ("heavy".to_owned(), 2usize),
        ("acct:work".to_owned(), 1usize),
    ])));
    let calls = Rc::new(std::cell::Cell::new(0usize));
    let seen_excludes = Rc::new(RefCell::new(Vec::new()));
    let make_host = || FakeCountHost {
        counts: Rc::clone(&counts),
        calls: Rc::clone(&calls),
        seen_excludes: Rc::clone(&seen_excludes),
    };
    let resolve = |_: &SeatRequest| -> std::result::Result<((), PlanFields), ResolveSeatError> {
        Ok(((), plan_fields_with_posture(Some("ask"), "host")))
    };
    let base_two = vec![
        SeatRequest::for_profile("claude"),
        SeatRequest::for_profile("claude"),
    ];
    let base_one = vec![SeatRequest::for_profile("claude")];

    let unused_input = build_launch_ctx_input(
        &pass_chain,
        LaunchCtxParams {
            origin: &origin,
            caller: None,
            paths: LaunchCtxPaths::Settled {
                checkout: &project_root,
                worktree_name: None,
            },
            facts: scope,
            fact_memo: None,
            now,
            context_override: None,
            exclude_launch: None,
        },
    )
    .unwrap()
    .unwrap();
    let mut unused_builder = SeatCtxBuilder::new(&unused_input, None, &base_one)
        .unwrap()
        .with_machine_host(make_host());
    let ctx = unused_builder.seat_ctx(0, None, None, None);
    let report = evaluate_seat(
        &pass_chain,
        "claude",
        &base_one[0],
        &ctx,
        Some(unused_builder.facts_mut()),
        resolve,
    );
    assert!(matches!(
        report.result.unwrap(),
        SeatEvalOutcome::Accepted { .. }
    ));
    assert_eq!(calls.get(), 0, "untouched chain must not run label census");

    let attempt1_memo = Rc::new(RefCell::new(AttemptFactMemo::default()));
    let tab0_input = build_launch_ctx_input(
        &tag_chain,
        LaunchCtxParams {
            origin: &origin,
            caller: None,
            paths: LaunchCtxPaths::Settled {
                checkout: &project_root,
                worktree_name: None,
            },
            facts: scope,
            fact_memo: Some(Rc::clone(&attempt1_memo)),
            now,
            context_override: None,
            exclude_launch: None,
        },
    )
    .unwrap()
    .unwrap();
    let mut tab0_builder = SeatCtxBuilder::new(&tab0_input, Some("duo"), &base_two)
        .unwrap()
        .with_machine_host(make_host());

    let ctx0 = tab0_builder.seat_ctx(0, Some("lead"), None, None);
    let report0 = evaluate_seat(
        &tag_chain,
        "lead",
        &base_two[0],
        &ctx0,
        Some(tab0_builder.facts_mut()),
        resolve,
    );
    let SeatEvalOutcome::Accepted {
        plan_json, labels, ..
    } = report0.result.unwrap()
    else {
        panic!("expected accepted seat 0");
    };
    assert_eq!(
        report0.trace.as_ref().unwrap().logs[0].message,
        "heavy=2 work=1 missing=0"
    );
    assert_eq!(calls.get(), 1);
    tab0_builder.record_plan(0, plan_json, &labels);

    counts.borrow_mut().insert("heavy".to_owned(), 99);

    let ctx1 = tab0_builder.seat_ctx(1, Some("worker"), None, None);
    let report1 = evaluate_seat(
        &tag_chain,
        "worker",
        &base_two[1],
        &ctx1,
        Some(tab0_builder.facts_mut()),
        resolve,
    );
    let SeatEvalOutcome::Accepted {
        plan_json: plan1,
        labels: labels1,
        ..
    } = report1.result.unwrap()
    else {
        panic!("expected accepted seat 1");
    };
    assert_eq!(
        report1.trace.as_ref().unwrap().logs[0].message,
        "heavy=3 work=1 missing=0"
    );
    assert_eq!(calls.get(), 1, "seat 1 must reuse attempt census");
    tab0_builder.record_plan(1, plan1, &labels1);

    let empty_seats_doc: serde_json::Map<String, Value> =
        serde_json::from_str(r#"{"launch": {"seats": []}}"#).unwrap();
    let empty_seats_override = ContextOverride::parse(&empty_seats_doc).unwrap();
    let tab1_input = build_launch_ctx_input(
        &tag_chain,
        LaunchCtxParams {
            origin: &origin,
            caller: None,
            paths: LaunchCtxPaths::Settled {
                checkout: &project_root,
                worktree_name: None,
            },
            facts: scope,
            fact_memo: Some(Rc::clone(&attempt1_memo)),
            now,
            context_override: Some(&empty_seats_override),
            exclude_launch: None,
        },
    )
    .unwrap()
    .unwrap();
    let mut tab1_builder = SeatCtxBuilder::new(&tab1_input, Some("duo"), &base_one)
        .unwrap()
        .with_machine_host(make_host());
    let tab1_ctx = tab1_builder.seat_ctx(0, Some("lead"), None, None);
    assert_eq!(tab1_ctx["launch"]["seats"], json!([]));
    let tab1_report = evaluate_seat(
        &tag_chain,
        "lead",
        &base_one[0],
        &tab1_ctx,
        Some(tab1_builder.facts_mut()),
        resolve,
    );
    assert!(matches!(
        tab1_report.result.unwrap(),
        SeatEvalOutcome::Accepted { .. }
    ));
    assert_eq!(
        tab1_report.trace.as_ref().unwrap().logs[0].message,
        "heavy=4 work=2 missing=0"
    );
    assert_eq!(
        calls.get(),
        1,
        "second tab in the same attempt must reuse attempt census and keep intra-launch tally"
    );

    let attempt2_input = build_launch_ctx_input(
        &tag_chain,
        LaunchCtxParams {
            origin: &origin,
            caller: None,
            paths: LaunchCtxPaths::Settled {
                checkout: &project_root,
                worktree_name: None,
            },
            facts: scope,
            fact_memo: None,
            now,
            context_override: None,
            exclude_launch: None,
        },
    )
    .unwrap()
    .unwrap();
    let mut attempt2_builder = SeatCtxBuilder::new(&attempt2_input, None, &base_one)
        .unwrap()
        .with_machine_host(make_host());
    let attempt2_ctx = attempt2_builder.seat_ctx(0, None, None, None);
    let attempt2_report = evaluate_seat(
        &tag_chain,
        "claude",
        &base_one[0],
        &attempt2_ctx,
        Some(attempt2_builder.facts_mut()),
        resolve,
    );
    assert!(matches!(
        attempt2_report.result.unwrap(),
        SeatEvalOutcome::Accepted { .. }
    ));
    assert_eq!(
        attempt2_report.trace.as_ref().unwrap().logs[0].message,
        "heavy=99 work=1 missing=0"
    );
    assert_eq!(calls.get(), 2, "fresh attempt must refresh census");

    let count_override_doc: serde_json::Map<String, Value> =
        serde_json::from_str(r#"{"counts": {"heavy": 5}}"#).unwrap();
    let count_override = ContextOverride::parse(&count_override_doc).unwrap();
    let ov_input = build_launch_ctx_input(
        &only_heavy_chain,
        LaunchCtxParams {
            origin: &origin,
            caller: None,
            paths: LaunchCtxPaths::Settled {
                checkout: &project_root,
                worktree_name: None,
            },
            facts: scope,
            fact_memo: None,
            now,
            context_override: Some(&count_override),
            exclude_launch: None,
        },
    )
    .unwrap()
    .unwrap();
    let mut ov_builder = SeatCtxBuilder::new(&ov_input, None, &base_two)
        .unwrap()
        .with_machine_host(make_host());
    let ov_ctx0 = ov_builder.seat_ctx(0, None, None, None);
    let ov_report0 = evaluate_seat(
        &only_heavy_chain,
        "seat0",
        &base_two[0],
        &ov_ctx0,
        Some(ov_builder.facts_mut()),
        resolve,
    );
    let SeatEvalOutcome::Accepted {
        plan_json: ov_plan0,
        labels: ov_labels0,
        ..
    } = ov_report0.result.unwrap()
    else {
        panic!("expected accepted override seat 0");
    };
    assert_eq!(
        ov_report0.trace.as_ref().unwrap().logs[0].message,
        "heavy=5"
    );
    assert_eq!(
        calls.get(),
        2,
        "overridden key must not trigger live label census"
    );
    ov_builder.record_plan(0, ov_plan0, &ov_labels0);

    let ov_ctx1 = ov_builder.seat_ctx(1, None, None, None);
    let ov_report1 = evaluate_seat(
        &only_heavy_chain,
        "seat1",
        &base_two[1],
        &ov_ctx1,
        Some(ov_builder.facts_mut()),
        resolve,
    );
    assert!(matches!(
        ov_report1.result.unwrap(),
        SeatEvalOutcome::Accepted { .. }
    ));
    assert_eq!(
        ov_report1.trace.as_ref().unwrap().logs[0].message,
        "heavy=6",
        "intra-launch tally must still add on top of --context counts override"
    );
    assert_eq!(calls.get(), 2);

    let ov_mixed = evaluate_seat(
        &heavy_then_work_chain,
        "seat1",
        &base_two[1],
        &ov_ctx1,
        Some(ov_builder.facts_mut()),
        resolve,
    );
    assert!(matches!(
        ov_mixed.result.unwrap(),
        SeatEvalOutcome::Accepted { .. }
    ));
    assert_eq!(
        ov_mixed.trace.as_ref().unwrap().logs[0].message,
        "heavy=6 work=1"
    );
    assert_eq!(
        calls.get(),
        3,
        "non-overridden key must fall back to live label census"
    );

    let exclude_id = crate::ids::AgentSessionId::from("source-launch-42");
    let exclude_input = build_launch_ctx_input(
        &only_heavy_chain,
        LaunchCtxParams {
            origin: &origin,
            caller: None,
            paths: LaunchCtxPaths::Settled {
                checkout: &project_root,
                worktree_name: None,
            },
            facts: scope,
            fact_memo: None,
            now,
            context_override: None,
            exclude_launch: Some(&exclude_id),
        },
    )
    .unwrap()
    .unwrap();
    let mut exclude_builder = SeatCtxBuilder::new(&exclude_input, None, &base_one)
        .unwrap()
        .with_machine_host(make_host());
    let exclude_ctx = exclude_builder.seat_ctx(0, None, None, None);
    let exclude_report = evaluate_seat(
        &only_heavy_chain,
        "claude",
        &base_one[0],
        &exclude_ctx,
        Some(exclude_builder.facts_mut()),
        resolve,
    );
    assert!(matches!(
        exclude_report.result.unwrap(),
        SeatEvalOutcome::Accepted { .. }
    ));
    assert_eq!(
        seen_excludes.borrow().last(),
        Some(&Some(exclude_id.clone()))
    );
}

#[test]
fn explain_layout_launch_runs_chain_with_context_overrides_and_writes_nothing() {
    use crate::config::effective::ProfileScope;
    use crate::harness::middleware::TraceOutcome;
    use crate::harness::plan::EmbeddedAdmission;
    use crate::harness::seat::LaunchKnobs;
    use crate::launcher::{
        ExplainLaunchError, ExplainLaunchRequest, explain_layout_launch, is_launch_refusal_error,
    };

    crate::testkit::read_only::run_in_sandbox(
        "RIMZ_TEST_MW_EXPLAIN_READ_ONLY",
        "launcher::middleware::tests::explain_layout_launch_runs_chain_with_context_overrides_and_writes_nothing",
        |env| {
            let project_root = env.home.join("repo");
            let mw_dir = env.rimz_home.join("middleware");
            let pressure_root = env.home.join("fake-proc");
            std::fs::create_dir_all(project_root.join(".git")).unwrap();
            std::fs::create_dir_all(&mw_dir).unwrap();
            std::fs::create_dir_all(pressure_root.join("proc/pressure")).unwrap();
            std::fs::write(
                pressure_root.join("proc/pressure/cpu"),
                "some avg10=1.25 avg60=2.50 avg300=3.00 total=10\n",
            )
            .unwrap();
            let project_root = std::fs::canonicalize(&project_root).unwrap();
            let workspace = dir_workspace(&project_root);
            let runtime = crate::RuntimePaths::for_project_root(&project_root).unwrap();
            let mut state = crate::StatePaths::for_project_root(&project_root).unwrap();
            runtime.ensure_dirs().unwrap();
            state.ensure_dirs().unwrap();
            state.bind_runtime_checkpoint(&runtime);
            crate::workspace::record::write(
                &state,
                &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
            )
            .unwrap();

            let work_home = install_claude_home(&env.home, "claude-work");
            let now = jiff::Timestamp::now();
            let now_ms = now.as_millisecond() as u64;
            let claude_work: crate::ids::LoginKey = "claude@work".parse().unwrap();
            let mut accounts = crate::agents::account::AccountsCache::default();
            accounts.logins.insert(
                claude_work.clone(),
                crate::agents::account::ProviderRecord {
                    ok: true,
                    probed_at_ms: now_ms,
                    login: Some(crate::agents::account::RecordedLogin::LoggedIn),
                    account: Some(crate::agents::AgentAccount {
                        plan: Some("max_5x".to_owned()),
                        plan_name: Some("Max 5x".to_owned()),
                        metered: Some(true),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            );
            crate::disk::atomic::write_temp_then_rename_cache(
                &runtime.shared_accounts_path(),
                &accounts,
            )
            .unwrap();
            crate::disk::atomic::write_temp_then_rename_cache(
                &crate::agents::account::RateLimitsCache::shared_path(&runtime),
                &crate::agents::account::RateLimitsCache {
                    entries: [(
                        claude_work.clone().into(),
                        crate::agents::RateLimitCacheEntry {
                            limits: crate::agents::AgentRateLimits {
                                windows: vec![crate::agents::RateLimitWindow {
                                    duration_mins: Some(300),
                                    used_percentage: Some(100),
                                    observed_at: Some(now - jiff::SignedDuration::from_mins(5)),
                                    resets_at: Some(now + jiff::SignedDuration::from_hours(1)),
                                    ..Default::default()
                                }],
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
                mw_dir.join("rewrite.js"),
                r#"
                export default function (req, ctx, next) {
                    log("rewriting model");
                    const plan = next({ ...req, model: "haiku" });
                    return note(plan, "pinned haiku");
                }
                "#,
            )
            .unwrap();
            std::fs::write(
                mw_dir.join("deny.js"),
                r#"
                export default function (req, ctx, next) {
                    log("rejecting");
                    return reject("blocked by policy", ["drop policy"]);
                }
                "#,
            )
            .unwrap();
            std::fs::write(
                mw_dir.join("pause.js"),
                r#"
                export default function (req, ctx, next) {
                    return hold("waiting for quota", { key: "quota-window" });
                }
                "#,
            )
            .unwrap();
            std::fs::write(
                mw_dir.join("boom.js"),
                r#"
                export default function (req, ctx, next) {
                    throw new Error("boom-sentinel");
                }
                "#,
            )
            .unwrap();
            std::fs::write(
                mw_dir.join("swallow.js"),
                r#"
                export default function (req, ctx, next) {
                    try {
                        return next(req);
                    } catch (_err) {
                        return next({ ...req, model: "haiku" });
                    }
                }
                "#,
            )
            .unwrap();
            std::fs::write(
                mw_dir.join("context_branch.js"),
                r#"
                export default function (req, ctx, next) {
                    const leftRoom = ctx.reading("window.5h.left", { provider: "claude" });
                    const leftWork = ctx.reading("window.5h.left", { provider: "claude", account: "work" });
                    const cpu = ctx.machine.pressure.cpu.avg10;
                    const disk = ctx.machine.disk_free_bytes;
                    const accCount = ctx.accounts.length;
                    log(`origin=${ctx.origin} cwd=${ctx.launch.cwd} checkout=${ctx.launch.checkout} cpu=${cpu} disk=${disk} leftRoom=${leftRoom} leftWork=${leftWork} accs=${accCount}`);
                    if (ctx.origin === "loop" && cpu >= 90 && disk === 987654 && leftRoom === "12" && leftWork === "80" && accCount === 1) {
                        return next({ ...req, model: "haiku" });
                    }
                    return next({ ...req, model: "sonnet" });
                }
                "#,
            )
            .unwrap();
            std::fs::write(
                mw_dir.join("now_check.js"),
                r#"
                export default function (req, ctx, next) {
                    const left = ctx.reading("window.5h.left", { provider: "claude" });
                    const acc = ctx.accounts.find(row => row.account === "claude@work");
                    const accLeft = acc && acc.window_readings && acc.window_readings["5h"]
                        ? acc.window_readings["5h"].remaining_percentage
                        : null;
                    const plan = next(req);
                    log(`left=${left} accLeft=${accLeft} ready=${plan.ready} reason=${plan.reason}`);
                    if (left === "100" && accLeft === 100 && plan.ready === "no" && plan.reason === "exhausted") {
                        return next({ ...req, model: "haiku" });
                    }
                    return plan;
                }
                "#,
            )
            .unwrap();
            std::fs::write(
                mw_dir.join("count_branch.js"),
                r#"
                export default function (req, ctx, next) {
                    const heavy = ctx.count("heavy");
                    const liveOnly = ctx.count("live-only");
                    log(`heavy=${heavy} liveOnly=${liveOnly}`);
                    if (heavy === 2 && liveOnly === 1) {
                        return next({ ...req, model: "haiku" });
                    }
                    return next({ ...req, model: "sonnet" });
                }
                "#,
            )
            .unwrap();
            std::fs::write(
                mw_dir.join("starts_branch.js"),
                r#"
                export default function (req, ctx, next) {
                    const heavyHour = ctx.count("heavy", { per: "1h" });
                    log(`heavyHour=${heavyHour}`);
                    if (heavyHour === 1) {
                        return next({ ...req, model: "haiku" });
                    }
                    return next({ ...req, model: "sonnet" });
                }
                "#,
            )
            .unwrap();
            let explain_reservations = env.rimz_home.join("launch-reservations");
            std::fs::create_dir_all(&explain_reservations).unwrap();
            std::fs::write(
                explain_reservations.join("live-only-seat.json"),
                serde_json::to_vec(&json!({
                    "version": 1,
                    "seat_id": "live-only-seat",
                    "workspace_id": workspace.workspace_id,
                    "owner": { "pid": std::process::id() },
                    "labels": ["live-only"],
                    "created_ms": now_ms,
                }))
                .unwrap(),
            )
            .unwrap();

            let explain_starts = env.rimz_home.join("launch-starts");
            std::fs::create_dir_all(&explain_starts).unwrap();
            std::fs::write(
                explain_starts.join("starts.jsonl"),
                format!(
                    "{}\n",
                    json!({
                        "version": 1,
                        "seat_id": "prior-start-seat",
                        "started_ms": now_ms,
                        "labels": ["heavy"],
                    })
                ),
            )
            .unwrap();

            std::fs::write(
                mw_dir.join("data_branch.js"),
                r#"
                export default function (req, ctx, next) {
                    const billing = ctx.data.billing;
                    const never = ctx.data.never;
                    const extra = ctx.data.extra;
                    log(`seats=${billing.value.seats} never=${never.error} extra=${extra === undefined ? "absent" : extra.error}`);
                    if (billing.value.seats === 3 && billing.ageMs === 60000 && never.error === "not refreshed yet" && extra === undefined) {
                        return next({ ...req, model: "haiku" });
                    }
                    return next({ ...req, model: "sonnet" });
                }
                "#,
            )
            .unwrap();
            let data_dir = env.rimz_home.join("cache/middleware-data");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::write(
                data_dir.join("billing.json"),
                serde_json::to_vec(&json!({
                    "v": 1,
                    "command": ["gh", "api", "billing"],
                    "value": { "seats": 3 },
                    "read_at": (now - jiff::SignedDuration::from_secs(60)).to_string(),
                    "last_attempt_at": (now - jiff::SignedDuration::from_secs(60)).to_string(),
                    "error": null,
                }))
                .unwrap(),
            )
            .unwrap();

            let load_machine_with = |launch_entries: &[&str], extra: &str| {
                let list = launch_entries
                    .iter()
                    .map(|stem| format!("{stem:?}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let toml = format!(
                    "[accounts.claude.work]\nhome = {work_home:?}\nhistory = \"standalone\"\n[accounts.use]\nclaude = \"work\"\n[middleware]\nlaunch = [{list}]\n{extra}"
                );
                let cfg_path = env.rimz_home.join("config.toml");
                MachineConfig::parse_text(&cfg_path, &toml, &env.rimz_home).unwrap()
            };
            let load_machine = |launch_entries: &[&str]| load_machine_with(launch_entries, "");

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
                let roots = [
                    env.home.as_path(),
                    env.rimz_home.as_path(),
                    env.xdg_state.as_path(),
                    env.xdg_cache.as_path(),
                    env.xdg_runtime.as_path(),
                    state.root.as_path(),
                    runtime.root.as_path(),
                ];
                let before = crate::testkit::read_only::snapshot_tree(&roots);

                let empty_machine = load_machine(&[]);
                let effective =
                    crate::config::effective::load(&empty_machine, &workspace.project_root)
                        .unwrap();
                let base_seat = SeatRequest::for_profile("claude");
                let knobs = LaunchKnobs::default();

                let empty_out = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &empty_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: None,
                    now,
                })
                .expect("empty chain must succeed");
                assert!(empty_out.trace.is_none());
                assert_eq!(empty_out.login.name().as_str(), "work");

                let bad_ctx: serde_json::Map<String, Value> =
                    serde_json::from_str(r#"{"bogus": 1}"#).unwrap();
                let bad_ctx_err = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &empty_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: Some(&bad_ctx),
                    now,
                })
                .err()
                .expect("invalid context must fail even with empty chain");
                assert!(matches!(bad_ctx_err, ExplainLaunchError::InvalidContext(_)));

                let multi_seat = SeatRequest::for_profile("claude,codex");
                let multi_err = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &empty_machine,
                    effective: &effective,
                    seat: &multi_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: None,
                    now,
                })
                .err()
                .expect("multi-cell layout must fail");
                match multi_err {
                    ExplainLaunchError::Failed { error, trace, .. } => {
                        assert!(error.to_string().contains("explain describes one agent"));
                        assert!(trace.is_none());
                    }
                    other => panic!("unexpected error variant: {other:?}"),
                }

                let missing_machine = load_machine(&["missing"]);
                let missing_err = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &missing_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: None,
                    now,
                })
                .err()
                .expect("missing middleware must fail");
                match missing_err {
                    ExplainLaunchError::Failed { error, trace, .. } => {
                        assert!(is_launch_refusal_error(&error));
                        assert!(error.to_string().contains("middleware/missing.js"));
                        assert!(trace.is_none());
                    }
                    other => panic!("unexpected error variant: {other:?}"),
                }

                let rewrite_machine = load_machine(&["rewrite"]);
                let rewrite_out = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &rewrite_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: None,
                    now,
                })
                .expect("rewrite chain must accept");
                let cell = rewrite_out.layout.agent_cells().next().unwrap();
                assert_eq!(cell.launch.model.as_deref(), Some("haiku"));
                let stamp = cell.launch.middleware.as_ref().expect("stamp attached");
                assert_eq!(stamp.notes, vec!["pinned haiku".to_owned()]);
                let trace = rewrite_out.trace.expect("trace present");
                assert_eq!(trace.chain.len(), 1);
                assert_eq!(trace.chain[0].stem, "rewrite");
                assert_eq!(trace.logs.len(), 1);
                assert!(trace.logs[0].returned);
                assert!(matches!(trace.result, TraceOutcome::Plan { .. }));

                let reject_machine = load_machine(&["deny"]);
                let reject_err = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &reject_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: None,
                    now,
                })
                .err()
                .expect("reject chain must fail");
                match reject_err {
                    ExplainLaunchError::Failed { error, trace, .. } => {
                        assert!(is_launch_refusal_error(&error));
                        assert!(error.to_string().contains("blocked by policy"));
                        let trace = trace.expect("reject must carry trace");
                        assert!(matches!(trace.result, TraceOutcome::Reject { .. }));
                    }
                    other => panic!("unexpected error variant: {other:?}"),
                }

                let hold_machine = load_machine(&["pause"]);
                let started = std::time::Instant::now();
                let hold_err = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &hold_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: None,
                    now,
                })
                .err()
                .expect("hold chain must fail immediately");
                assert!(started.elapsed() < Duration::from_secs(2));
                match hold_err {
                    ExplainLaunchError::Failed { error, trace, .. } => {
                        assert!(matches!(
                            error.downcast_ref::<MiddlewareError>(),
                            Some(MiddlewareError::Hold { key, .. }) if key == "quota-window"
                        ));
                        let trace = trace.expect("hold must carry trace");
                        assert!(matches!(trace.result, TraceOutcome::Hold { .. }));
                    }
                    other => panic!("unexpected error variant: {other:?}"),
                }

                let fault_machine = load_machine(&["swallow", "boom"]);
                let fault_err = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &fault_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: None,
                    now,
                })
                .err()
                .expect("swallowed fault must still fail");
                match fault_err {
                    ExplainLaunchError::Failed { error, trace, .. } => {
                        assert!(is_launch_refusal_error(&error));
                        assert!(error.to_string().contains("middleware/boom.js"));
                        let trace = trace.expect("fault must carry trace");
                        assert!(matches!(trace.result, TraceOutcome::Fault { .. }));
                    }
                    other => panic!("unexpected error variant: {other:?}"),
                }

                let branch_machine = load_machine(&["context_branch"]);
                let ctx_doc: serde_json::Map<String, Value> = serde_json::from_str(
                    r#"{
                        "origin": "loop",
                        "launch": { "cwd": "/tmp/custom-cwd" },
                        "machine": { "pressure": { "cpu": { "avg10": 95 } } },
                        "accounts": [{ "kind": "claude", "account": "claude@fake", "status": "ready" }],
                        "agents": [],
                        "reading": {
                            "window.5h.left": { "claude": "12", "claude@work": "80" },
                            "ci[main]": "passed"
                        }
                    }"#,
                )
                .unwrap();
                let branch_out = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &branch_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: Some(&ctx_doc),
                    now,
                })
                .expect("context branch must succeed");
                assert_eq!(
                    branch_out
                        .layout
                        .agent_cells()
                        .next()
                        .unwrap()
                        .launch
                        .model
                        .as_deref(),
                    Some("haiku")
                );
                let branch_trace = branch_out.trace.expect("trace present");
                assert!(
                    branch_trace
                        .facts
                        .contains(&FactKey::Property("machine".to_owned()))
                );
                assert!(
                    branch_trace
                        .facts
                        .contains(&FactKey::Property("accounts".to_owned()))
                );
                assert!(
                    !branch_trace
                        .facts
                        .contains(&FactKey::Property("agents".to_owned()))
                );
                assert!(branch_trace.facts.contains(&FactKey::Reading {
                    key: "window.5h.left".to_owned(),
                    provider: Some("claude".to_owned()),
                    account: None,
                }));
                assert!(branch_trace.facts.contains(&FactKey::Reading {
                    key: "window.5h.left".to_owned(),
                    provider: Some("claude".to_owned()),
                    account: Some("work".to_owned()),
                }));
                assert!(!branch_trace.facts.iter().any(|fact| {
                    matches!(fact, FactKey::Reading { key, .. } if key == "ci[main]")
                }));

                let now_machine = load_machine(&["now_check"]);
                let after_reset = (now + jiff::SignedDuration::from_hours(2)).to_string();
                let now_doc: serde_json::Map<String, Value> =
                    serde_json::from_value(json!({ "now": after_reset })).unwrap();
                let now_out = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &now_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: Some(&now_doc),
                    now,
                })
                .expect("now override must project un-overridden facts at overridden now");
                assert_eq!(
                    now_out
                        .layout
                        .agent_cells()
                        .next()
                        .unwrap()
                        .launch
                        .model
                        .as_deref(),
                    Some("haiku")
                );

                let count_machine = load_machine(&["count_branch"]);
                let count_live = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &count_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: None,
                    now,
                })
                .expect("live count explain must succeed");
                assert_eq!(
                    count_live
                        .layout
                        .agent_cells()
                        .next()
                        .unwrap()
                        .launch
                        .model
                        .as_deref(),
                    Some("sonnet")
                );
                let count_live_trace = count_live.trace.expect("trace present");
                assert_eq!(
                    count_live_trace.facts,
                    vec![
                        FactKey::Count {
                            key: "heavy".to_owned(),
                            per: None,
                        },
                        FactKey::Count {
                            key: "live-only".to_owned(),
                            per: None,
                        },
                    ]
                );

                let counts_doc: serde_json::Map<String, Value> =
                    serde_json::from_str(r#"{"counts": {"heavy": 2}}"#).unwrap();
                let count_overridden = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &count_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: Some(&counts_doc),
                    now,
                })
                .expect("counts override explain must succeed");
                assert_eq!(
                    count_overridden
                        .layout
                        .agent_cells()
                        .next()
                        .unwrap()
                        .launch
                        .model
                        .as_deref(),
                    Some("haiku")
                );

                let bad_counts_doc: serde_json::Map<String, Value> =
                    serde_json::from_str(r#"{"counts": {"heavy": -1}}"#).unwrap();
                let bad_counts_err = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &count_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: Some(&bad_counts_doc),
                    now,
                })
                .err()
                .expect("negative count must fail");
                assert!(matches!(
                    bad_counts_err,
                    ExplainLaunchError::InvalidContext(_)
                ));

                let starts_machine = load_machine(&["starts_branch"]);
                let starts_live = explain_layout_launch(ExplainLaunchRequest {
                    workspace: &workspace,
                    runtime: &runtime,
                    state: &state,
                    snapshot: None,
                    machine: &starts_machine,
                    effective: &effective,
                    seat: &base_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    budget: None,
                    lane: None,
                    embedded: EmbeddedAdmission::Inspect,
                    agents: &[],
                    context: None,
                    now,
                })
                .expect("live windowed count explain must succeed");
                assert_eq!(
                    starts_live
                        .layout
                        .agent_cells()
                        .next()
                        .unwrap()
                        .launch
                        .model
                        .as_deref(),
                    Some("haiku")
                );
                let starts_live_trace = starts_live.trace.expect("trace present");
                assert_eq!(
                    starts_live_trace.facts,
                    vec![FactKey::Count {
                        key: "heavy".to_owned(),
                        per: Some("1h".to_owned()),
                    }]
                );

                let data_machine = load_machine_with(
                    &["data_branch"],
                    "[middleware.data.billing]\ncommand = [\"gh\", \"api\", \"billing\"]\n[middleware.data.never]\ncommand = [\"gh\", \"api\", \"never\"]\n",
                );
                let explain_data = |context: Option<&serde_json::Map<String, Value>>| {
                    explain_layout_launch(ExplainLaunchRequest {
                        workspace: &workspace,
                        runtime: &runtime,
                        state: &state,
                        snapshot: None,
                        machine: &data_machine,
                        effective: &effective,
                        seat: &base_seat,
                        knobs: &knobs,
                        scope: ProfileScope::Agents,
                        budget: None,
                        lane: None,
                        embedded: EmbeddedAdmission::Inspect,
                        agents: &[],
                        context,
                        now,
                    })
                };
                let data_fact = |name: &str, error: Option<&str>| FactKey::Data {
                    name: name.to_owned(),
                    error: error.map(str::to_owned),
                };
                let data_live = explain_data(None).expect("live data explain must succeed");
                assert_eq!(
                    data_live
                        .layout
                        .agent_cells()
                        .next()
                        .unwrap()
                        .launch
                        .model
                        .as_deref(),
                    Some("haiku")
                );
                assert_eq!(
                    data_live.trace.expect("trace present").facts,
                    vec![
                        data_fact("billing", None),
                        data_fact("never", Some("not refreshed yet")),
                    ]
                );

                let later_doc: serde_json::Map<String, Value> = serde_json::from_value(
                    json!({ "now": (now + jiff::SignedDuration::from_secs(60)).to_string() }),
                )
                .unwrap();
                assert_eq!(
                    explain_data(Some(&later_doc))
                        .expect("later explain must succeed")
                        .layout
                        .agent_cells()
                        .next()
                        .unwrap()
                        .launch
                        .model
                        .as_deref(),
                    Some("sonnet"),
                    "ageMs is measured against the overridden ctx.now"
                );

                let data_doc: serde_json::Map<String, Value> = serde_json::from_str(
                    r#"{"data": {"billing": {"value": {"seats": 1}}, "extra": {"error": "boom"}}}"#,
                )
                .unwrap();
                let data_overridden =
                    explain_data(Some(&data_doc)).expect("data override explain must succeed");
                assert_eq!(
                    data_overridden
                        .layout
                        .agent_cells()
                        .next()
                        .unwrap()
                        .launch
                        .model
                        .as_deref(),
                    Some("sonnet")
                );
                assert_eq!(
                    data_overridden.trace.expect("trace present").facts,
                    vec![
                        data_fact("billing", None),
                        data_fact("never", Some("not refreshed yet")),
                        data_fact("extra", Some("boom")),
                    ]
                );

                let bad_data_doc: serde_json::Map<String, Value> =
                    serde_json::from_str(r#"{"data": {"Billing": {}}}"#).unwrap();
                assert!(matches!(
                    explain_data(Some(&bad_data_doc)).err(),
                    Some(ExplainLaunchError::InvalidContext(_))
                ));

                let after = crate::testkit::read_only::snapshot_tree(&roots);
                assert_eq!(before, after, "explain_layout_launch must write nothing");
                assert!(
                    !log_path().exists(),
                    "explain_layout_launch must never write middleware.log.jsonl"
                );
            });
        },
    );
}

#[test]
fn middleware_parses_exposed_timestamps_at_nanosecond_precision() {
    let dir = tempfile::tempdir().unwrap();
    let project_root = dir.path().join("repo");
    let mw_dir = dir.path().join("mw");
    std::fs::create_dir_all(&project_root).unwrap();
    std::fs::create_dir_all(&mw_dir).unwrap();

    let workspace = dir_workspace(&project_root);
    let state = crate::StatePaths::for_project_root_under(&project_root, dir.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, dir.path());
    runtime.ensure_shared_dirs().unwrap();

    let work_home = install_claude_home(dir.path(), "claude-work");
    let config_toml = format!(
        "[accounts.claude.work]\nhome = {work_home:?}\nhistory = \"standalone\"\n[accounts.use]\nclaude = \"work\"\n"
    );
    let machine =
        MachineConfig::parse_text(&dir.path().join("config.toml"), &config_toml, dir.path())
            .unwrap();

    let now: jiff::Timestamp = "2026-12-15T21:36:58.231109876Z".parse().unwrap();
    let observed_at: jiff::Timestamp = "2026-12-15T21:31:58.123456789Z".parse().unwrap();
    let resets_at: jiff::Timestamp = "2026-12-15T22:36:58.654321987Z".parse().unwrap();
    let read_at: jiff::Timestamp = "2026-12-15T21:35:00.987654321Z".parse().unwrap();
    let override_now_raw = "2026-12-15T23:36:58.456789123+02:00";
    let override_now: jiff::Timestamp = override_now_raw.parse().unwrap();

    let work_key: crate::ids::LoginKey = "claude@work".parse().unwrap();
    let mut accounts = crate::agents::account::AccountsCache::default();
    accounts.logins.insert(
        work_key.clone(),
        crate::agents::account::ProviderRecord {
            ok: true,
            probed_at_ms: now.as_millisecond() as u64,
            login: Some(crate::agents::account::RecordedLogin::LoggedIn),
            account: Some(crate::agents::AgentAccount {
                plan: Some("max_5x".to_owned()),
                plan_name: Some("Max 5x".to_owned()),
                metered: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    crate::disk::atomic::write_temp_then_rename_cache(&runtime.shared_accounts_path(), &accounts)
        .unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(&runtime),
        &crate::agents::account::RateLimitsCache {
            entries: [(
                work_key.clone().into(),
                crate::agents::RateLimitCacheEntry {
                    limits: crate::agents::AgentRateLimits {
                        windows: vec![crate::agents::RateLimitWindow {
                            duration_mins: Some(300),
                            used_percentage: Some(40),
                            observed_at: Some(observed_at),
                            resets_at: Some(resets_at),
                            ..Default::default()
                        }],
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

    let script = format!(
        r#"
        export default function (req, ctx, next) {{
            const check = (label, raw, expected) => {{
                if (typeof raw !== "string") throw new Error(`${{label}} missing: ${{raw}}`);
                const ctorMs = new Date(raw).getTime();
                const parseMs = Date.parse(raw);
                if (ctorMs !== expected || parseMs !== expected) {{
                    throw new Error(`${{label}} (${{raw}}): ctor=${{ctorMs}} parse=${{parseMs}} expected=${{expected}}`);
                }}
            }};
            const expectedNow = ctx.now === {override_now_raw:?} ? {override_now_ms} : {now_ms};
            check("ctx.now", ctx.now, expectedNow);
            const plan = next(req);
            check("plan.readAt", plan.readAt, {read_at_ms});
            const work = ctx.accounts.find(row => row.account === "claude@work");
            if (!work || !work.windows || work.windows.length === 0) {{
                throw new Error("missing claude@work window");
            }}
            check("window.observed_at", work.windows[0].observed_at, {observed_ms});
            check("window.resets_at", work.windows[0].resets_at, {resets_ms});
            return plan;
        }}
        "#,
        now_ms = now.as_millisecond(),
        override_now_ms = override_now.as_millisecond(),
        read_at_ms = read_at.as_millisecond(),
        observed_ms = observed_at.as_millisecond(),
        resets_ms = resets_at.as_millisecond(),
    );
    std::fs::write(mw_dir.join("timestamps.js"), script).unwrap();

    let chain = Chain::load(&mw_dir, &["timestamps".to_owned()]).unwrap();
    let origin = LaunchOriginContext::resolve(Starter::Human, None, None, None, false, false);
    let base = SeatRequest::for_profile("claude");
    let override_doc: serde_json::Map<String, Value> =
        serde_json::from_value(json!({ "now": override_now_raw })).unwrap();
    let context_override = ContextOverride::parse(&override_doc).unwrap();

    let Cell::Agent(cell) = Cell::agent(AgentKind::new_unchecked("claude")) else {
        unreachable!("Cell::agent always returns Cell::Agent");
    };
    let login = crate::agents::session_login(
        &AgentKind::new_unchecked("claude"),
        Some(&"work".parse().unwrap()),
        &machine.accounts,
    )
    .unwrap();
    let seat = ResolvedSeat {
        cell,
        login,
        isolation: Isolation::Host,
        readiness: SeatReadiness {
            status: SeatReadinessStatus::Yes,
            checked_at: Some(read_at),
        },
        team_name: None,
        inferred_lane: None,
        qualified_spec: None,
        isolation_clamp: None,
        permission_clamp: None,
        yolo_sandbox: false,
        warnings: Vec::new(),
    };
    let plan_fields = build_plan_fields(&seat);

    for (label, active_override) in [
        ("live_timestamps", None),
        ("context_now_override", Some(&context_override)),
    ] {
        let input = build_launch_ctx_input(
            &chain,
            LaunchCtxParams {
                origin: &origin,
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
                    room_accounts: no_selection(),
                },
                fact_memo: None,
                now: active_override
                    .and_then(ContextOverride::now)
                    .unwrap_or(now),
                context_override: active_override,
                exclude_launch: None,
            },
        )
        .unwrap()
        .unwrap();
        let mut builder = SeatCtxBuilder::new(&input, None, std::slice::from_ref(&base)).unwrap();
        let seat_ctx = builder.seat_ctx(0, None, None, None);
        let report = evaluate_seat(
            &chain,
            "claude",
            &base,
            &seat_ctx,
            Some(builder.facts_mut()),
            |_| Ok(((), plan_fields.clone())),
        );
        match report.result {
            Ok(SeatEvalOutcome::Accepted { .. }) => {}
            Ok(SeatEvalOutcome::Hold { reason, .. }) => panic!("{label}: unexpected hold {reason}"),
            Err(err) => panic!("{label}: failed to parse exposed timestamps: {err}"),
        }
    }
}

#[test]
fn machine_log_caps_trace_plan_labels_at_32_and_skips_quiet_label_only_accept() {
    use crate::harness::middleware::{LogEntry, TraceMiddleware, TraceOutcome, TracePlan};

    let dir = tempfile::tempdir().unwrap();
    let log_file = dir.path().join("middleware.log.jsonl");
    let project_root = dir.path().join("repo");
    let workspace_id = crate::ids::WorkspaceId::from_project_root(&project_root);
    let at = jiff::Timestamp::from_millisecond(1_760_000_000_000).unwrap();
    let mw_file = dir.path().join("label.js");

    let mut logger =
        AttemptMiddlewareLogger::new(workspace_id.clone(), project_root.clone(), "typed", None)
            .with_path(log_file.clone());

    let many_labels: BTreeSet<String> = (0..40).map(|idx| format!("lbl-{idx:02}")).collect();
    let base_chain = vec![TraceMiddleware {
        stem: "label".to_owned(),
        file: mw_file.clone(),
    }];

    let quiet_labeled = EvalTrace {
        chain: base_chain.clone(),
        next_calls: Vec::new(),
        result: TraceOutcome::Plan {
            plan: Box::new(TracePlan {
                request: SeatRequest::for_profile("claude"),
                fields: plan_fields_with_posture(Some("ask"), "host"),
                notes: Vec::new(),
                labels: ["acct:work", "heavy"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                limits: Vec::new(),
            }),
        },
        logs: Vec::new(),
        facts: Vec::new(),
    };
    logger.record_accepted(
        &[SeatTraceEntry {
            seat: "claude".to_owned(),
            trace: quiet_labeled,
        }],
        at,
    );
    assert!(
        !log_file.exists(),
        "quiet label-only accept must write no machine log record"
    );

    let logged_many = EvalTrace {
        chain: base_chain.clone(),
        next_calls: Vec::new(),
        result: TraceOutcome::Plan {
            plan: Box::new(TracePlan {
                request: SeatRequest::for_profile("claude"),
                fields: plan_fields_with_posture(Some("ask"), "host"),
                notes: Vec::new(),
                labels: many_labels,
                limits: Vec::new(),
            }),
        },
        logs: vec![LogEntry {
            stem: "label".to_owned(),
            file: mw_file.clone(),
            message: "attached 40 labels".to_owned(),
            next_call: None,
            returned: true,
        }],
        facts: Vec::new(),
    };
    logger.record_accepted(
        &[SeatTraceEntry {
            seat: "claude".to_owned(),
            trace: logged_many,
        }],
        at,
    );
    let raw = std::fs::read_to_string(&log_file).unwrap();
    let rec: MiddlewareLogRecord = serde_json::from_str(raw.trim()).unwrap();
    assert!(rec.truncated, "more than 32 labels must set truncated");
    let TraceOutcome::Plan { plan } = &rec.trace.as_ref().unwrap().result else {
        panic!("expected plan outcome");
    };
    assert_eq!(plan.labels.len(), 32);
    assert!(plan.labels.contains("lbl-00"));
    assert!(plan.labels.contains("lbl-31"));
    assert!(!plan.labels.contains("lbl-32"));

    let long_chain: Vec<TraceMiddleware> = (0..180)
        .map(|idx| TraceMiddleware {
            stem: format!("policy-{idx:03}"),
            file: PathBuf::from(format!("/mw/{}/policy-{idx:03}.js", "p".repeat(300))),
        })
        .collect();
    let oversized = MiddlewareLogRecord {
        at,
        workspace_id,
        project_root,
        origin: "typed".to_owned(),
        seat: Some("claude".to_owned()),
        trace: Some(EvalTrace {
            chain: long_chain,
            next_calls: Vec::new(),
            result: TraceOutcome::Plan {
                plan: Box::new(TracePlan {
                    request: SeatRequest::for_profile("claude"),
                    fields: plan_fields_with_posture(Some("ask"), "host"),
                    notes: Vec::new(),
                    labels: (0..32)
                        .map(|idx| format!("shed-{idx:02}-{}", "x".repeat(110)))
                        .collect(),
                    limits: Vec::new(),
                }),
            },
            logs: Vec::new(),
            facts: Vec::new(),
        }),
        load_error: None,
        truncated: false,
    };
    assert!(serde_json::to_string(&oversized).unwrap().len() > 64 * 1024);
    let capped = capped_record(&oversized);
    assert!(capped.truncated);
    assert!(serde_json::to_string(&capped).unwrap().len() <= 64 * 1024);
    let TraceOutcome::Plan { plan: shed_plan } = &capped.trace.as_ref().unwrap().result else {
        panic!("expected shed plan outcome");
    };
    assert!(
        shed_plan.labels.is_empty(),
        "64 KiB shedding pass must clear plan.labels"
    );
}

#[test]
fn machine_log_caps_trace_limits_at_32_and_sheds_them_over_64kib() {
    use crate::harness::middleware::{
        LogEntry, TraceLimit, TraceMiddleware, TraceOutcome, TracePlan,
    };

    let dir = tempfile::tempdir().unwrap();
    let log_file = dir.path().join("middleware.log.jsonl");
    let project_root = dir.path().join("repo");
    let workspace_id = crate::ids::WorkspaceId::from_project_root(&project_root);
    let at = jiff::Timestamp::from_millisecond(1_760_000_000_000).unwrap();
    let mw_file = dir.path().join("limit.js");

    let mut logger =
        AttemptMiddlewareLogger::new(workspace_id.clone(), project_root.clone(), "typed", None)
            .with_path(log_file.clone());

    let many_limits: Vec<TraceLimit> = (0..40)
        .map(|idx| TraceLimit {
            key: format!("lim-{idx:02}"),
            max: idx + 1,
            per: (idx % 2 == 1).then(|| "1h".to_owned()),
        })
        .collect();
    let logged_many = EvalTrace {
        chain: vec![TraceMiddleware {
            stem: "limit".to_owned(),
            file: mw_file.clone(),
        }],
        next_calls: Vec::new(),
        result: TraceOutcome::Plan {
            plan: Box::new(TracePlan {
                request: SeatRequest::for_profile("claude"),
                fields: plan_fields_with_posture(Some("ask"), "host"),
                notes: Vec::new(),
                labels: BTreeSet::new(),
                limits: many_limits,
            }),
        },
        logs: vec![LogEntry {
            stem: "limit".to_owned(),
            file: mw_file,
            message: "attached 40 limits".to_owned(),
            next_call: None,
            returned: true,
        }],
        facts: Vec::new(),
    };
    logger.record_accepted(
        &[SeatTraceEntry {
            seat: "claude".to_owned(),
            trace: logged_many,
        }],
        at,
    );
    let raw = std::fs::read_to_string(&log_file).unwrap();
    let rec: MiddlewareLogRecord = serde_json::from_str(raw.trim()).unwrap();
    assert!(rec.truncated, "more than 32 limits must set truncated");
    let TraceOutcome::Plan { plan } = &rec.trace.as_ref().unwrap().result else {
        panic!("expected plan outcome");
    };
    assert_eq!(plan.limits.len(), 32);
    assert_eq!(plan.limits[0].key, "lim-00");
    assert_eq!(plan.limits[31].key, "lim-31");

    let long_chain: Vec<TraceMiddleware> = (0..180)
        .map(|idx| TraceMiddleware {
            stem: format!("policy-{idx:03}"),
            file: PathBuf::from(format!("/mw/{}/policy-{idx:03}.js", "p".repeat(300))),
        })
        .collect();
    let oversized = MiddlewareLogRecord {
        at,
        workspace_id,
        project_root,
        origin: "typed".to_owned(),
        seat: Some("claude".to_owned()),
        trace: Some(EvalTrace {
            chain: long_chain,
            next_calls: Vec::new(),
            result: TraceOutcome::Plan {
                plan: Box::new(TracePlan {
                    request: SeatRequest::for_profile("claude"),
                    fields: plan_fields_with_posture(Some("ask"), "host"),
                    notes: Vec::new(),
                    labels: BTreeSet::new(),
                    limits: (0..32)
                        .map(|idx| TraceLimit {
                            key: format!("shed-{idx:02}-{}", "x".repeat(110)),
                            max: 2,
                            per: Some("1h".to_owned()),
                        })
                        .collect(),
                }),
            },
            logs: Vec::new(),
            facts: Vec::new(),
        }),
        load_error: None,
        truncated: false,
    };
    assert!(serde_json::to_string(&oversized).unwrap().len() > 64 * 1024);
    let capped = capped_record(&oversized);
    assert!(capped.truncated);
    assert!(serde_json::to_string(&capped).unwrap().len() <= 64 * 1024);
    let TraceOutcome::Plan { plan: shed_plan } = &capped.trace.as_ref().unwrap().result else {
        panic!("expected shed plan outcome");
    };
    assert!(
        shed_plan.limits.is_empty(),
        "64 KiB shedding pass must clear plan.limits"
    );
}

#[test]
fn launch_fact_reader_splits_external_and_earlier_seats_for_limit_and_overrides() {
    struct FixedHost {
        counts: BTreeMap<String, usize>,
    }

    impl MachineHost for FixedHost {
        fn pressure(
            &self,
            _resource: crate::proc::pressure::Resource,
        ) -> Option<crate::proc::pressure::Pressure> {
            None
        }

        fn memory_available_bytes(&self) -> Option<u64> {
            None
        }

        fn disk_free_bytes(&self, _checkout: &Path) -> Option<u64> {
            None
        }

        fn label_census(
            &self,
            _exclude_launch: Option<&crate::ids::AgentSessionId>,
        ) -> crate::harness::throttle::LabelCensus {
            crate::harness::throttle::LabelCensus::from_counts(self.counts.clone())
        }
    }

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
    let scope = LaunchFactScope {
        runtime: &runtime,
        state: &state,
        workspace: &workspace,
        machine: &machine,
        room_accounts: no_selection(),
    };

    let memo = Rc::new(RefCell::new(AttemptFactMemo::default()));
    memo.borrow_mut()
        .record_accepted_labels(&["heavy".to_owned()].into_iter().collect());

    let mut reader = LaunchFactReader::new(scope, project_root.clone(), now, Rc::clone(&memo))
        .with_machine_host(FixedHost {
            counts: BTreeMap::from([("heavy".to_owned(), 2usize)]),
        });
    assert_eq!(
        reader.read_count("heavy", None).unwrap(),
        LabelCount {
            external: 2,
            earlier_seats: 1,
        }
    );
    let (_, sum) = reader
        .read(&FactKey::Count {
            key: "heavy".to_owned(),
            per: None,
        })
        .unwrap();
    assert_eq!(sum, json!(3));

    let override_map: serde_json::Map<String, Value> =
        serde_json::from_str(r#"{"counts":{"heavy":0}}"#).unwrap();
    let overrides = ContextOverride::parse(&override_map).unwrap();
    let mut overridden_reader = LaunchFactReader::new(scope, project_root, now, Rc::clone(&memo))
        .with_machine_host(FixedHost {
            counts: BTreeMap::from([("heavy".to_owned(), 9usize)]),
        })
        .with_overrides(Some(&overrides));
    assert_eq!(
        overridden_reader.read_count("heavy", None).unwrap(),
        LabelCount {
            external: 0,
            earlier_seats: 1,
        }
    );
    let (_, overridden_sum) = overridden_reader
        .read(&FactKey::Count {
            key: "heavy".to_owned(),
            per: None,
        })
        .unwrap();
    assert_eq!(overridden_sum, json!(1));
}

#[test]
fn context_override_parses_starts_canonicalizes_and_refuses_duplicates_and_bad_windows() {
    use crate::harness::middleware::LimitWindow;

    let valid: serde_json::Map<String, Value> =
        serde_json::from_str(r#"{"starts":{"heavy":{"60m":3,"24h":10}}}"#).unwrap();
    let parsed = ContextOverride::parse(&valid).expect("valid starts must parse");
    let one_hour = LimitWindow::parse("1h").unwrap();
    let one_day = LimitWindow::parse("1d").unwrap();
    assert_eq!(parsed.lookup_starts("heavy", one_hour), Some(3));
    assert_eq!(parsed.lookup_starts("heavy", one_day), Some(10));
    assert_eq!(
        parsed.lookup_starts("heavy", LimitWindow::parse("5m").unwrap()),
        None
    );

    let unknown: serde_json::Map<String, Value> = serde_json::from_str(r#"{"bogus":1}"#).unwrap();
    let unknown_err = ContextOverride::parse(&unknown).unwrap_err();
    assert!(
        unknown_err.contains("starts"),
        "unknown context key error must list `starts`: {unknown_err}"
    );

    for (case, raw, expected_sub) in [
        ("non-object starts", r#"{"starts":1}"#, "object"),
        ("empty label", r#"{"starts":{"":{"1h":1}}}"#, "starts"),
        (
            "non-object window map",
            r#"{"starts":{"heavy":2}}"#,
            "object",
        ),
        ("zero window", r#"{"starts":{"heavy":{"0s":1}}}"#, "1s"),
        (
            "over 30d window",
            r#"{"starts":{"heavy":{"31d":1}}}"#,
            "30d",
        ),
        ("malformed window", r#"{"starts":{"heavy":{"1w":1}}}"#, "1s"),
        (
            "duplicate canonical",
            r#"{"starts":{"heavy":{"60m":1,"1h":2}}}"#,
            "1h",
        ),
        (
            "negative count",
            r#"{"starts":{"heavy":{"1h":-1}}}"#,
            "non-negative",
        ),
        (
            "float count",
            r#"{"starts":{"heavy":{"1h":1.5}}}"#,
            "non-negative",
        ),
        (
            "string count",
            r#"{"starts":{"heavy":{"1h":"2"}}}"#,
            "non-negative",
        ),
    ] {
        let doc: serde_json::Map<String, Value> = serde_json::from_str(raw).unwrap();
        let err = ContextOverride::parse(&doc).expect_err(&format!("{case} must be refused"));
        assert!(
            err.contains(expected_sub),
            "{case}: expected {expected_sub:?} in {err}"
        );
    }
}

#[test]
fn launch_fact_reader_memoizes_launch_starts_once_respects_ctx_now_and_adds_earlier_seats() {
    use crate::harness::middleware::LimitWindow;
    use crate::harness::throttle::LaunchStarts;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingStartsHost {
        census_reads: Rc<AtomicUsize>,
        starts_reads: Rc<AtomicUsize>,
        starts: LaunchStarts,
    }

    impl MachineHost for CountingStartsHost {
        fn pressure(
            &self,
            _resource: crate::proc::pressure::Resource,
        ) -> Option<crate::proc::pressure::Pressure> {
            None
        }

        fn memory_available_bytes(&self) -> Option<u64> {
            None
        }

        fn disk_free_bytes(&self, _checkout: &Path) -> Option<u64> {
            None
        }

        fn label_census(
            &self,
            _exclude_launch: Option<&crate::ids::AgentSessionId>,
        ) -> crate::harness::throttle::LabelCensus {
            self.census_reads.fetch_add(1, Ordering::SeqCst);
            crate::harness::throttle::LabelCensus::from_counts(BTreeMap::from([(
                "heavy".to_owned(),
                1usize,
            )]))
        }

        fn launch_starts(&self) -> LaunchStarts {
            self.starts_reads.fetch_add(1, Ordering::SeqCst);
            self.starts.clone()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let project_root = dir.path().join("repo");
    std::fs::create_dir_all(&project_root).unwrap();
    let workspace = dir_workspace(&project_root);
    let state = crate::StatePaths::for_project_root_under(&project_root, dir.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, dir.path());
    let machine = MachineConfig::default();
    let base_ms: i64 = 2_000_000_000_000;
    let now = jiff::Timestamp::from_millisecond(base_ms).unwrap();
    let scope = LaunchFactScope {
        runtime: &runtime,
        state: &state,
        workspace: &workspace,
        machine: &machine,
        room_accounts: no_selection(),
    };

    let census_reads = Rc::new(AtomicUsize::new(0));
    let starts_reads = Rc::new(AtomicUsize::new(0));
    let starts = LaunchStarts::from_entries(
        &[("heavy", crate::ids::AgentSessionId::from("pending-1"))],
        &[
            (
                "heavy",
                crate::ids::AgentSessionId::from("recent-1"),
                (base_ms - 1_800_000) as u64,
            ),
            (
                "heavy",
                crate::ids::AgentSessionId::from("old-1"),
                (base_ms - 7_200_000) as u64,
            ),
        ],
    );
    let memo = Rc::new(RefCell::new(AttemptFactMemo::default()));
    memo.borrow_mut()
        .record_accepted_labels(&["heavy".to_owned()].into_iter().collect());

    let mut reader = LaunchFactReader::new(scope, project_root.clone(), now, Rc::clone(&memo))
        .with_machine_host(CountingStartsHost {
            census_reads: Rc::clone(&census_reads),
            starts_reads: Rc::clone(&starts_reads),
            starts: starts.clone(),
        });

    assert_eq!(
        reader.read_count("heavy", None).unwrap(),
        LabelCount {
            external: 1,
            earlier_seats: 1,
        }
    );
    assert_eq!(census_reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        starts_reads.load(Ordering::SeqCst),
        0,
        "concurrent count must not read launch_starts"
    );

    let one_hour = LimitWindow::parse("1h").unwrap();
    let one_day = LimitWindow::parse("1d").unwrap();
    assert_eq!(
        reader.read_count("heavy", Some(one_hour)).unwrap(),
        LabelCount {
            external: 2,
            earlier_seats: 1,
        },
        "1h window counts pending-1 + recent-1 (not old-1)"
    );
    assert_eq!(
        reader.read_count("heavy", Some(one_day)).unwrap(),
        LabelCount {
            external: 3,
            earlier_seats: 1,
        },
        "1d window counts pending-1 + recent-1 + old-1"
    );
    assert_eq!(
        starts_reads.load(Ordering::SeqCst),
        1,
        "launch_starts must be read at most once per attempt across windows"
    );
    let (_, sum_1h) = reader
        .read(&FactKey::Count {
            key: "heavy".to_owned(),
            per: Some("1h".to_owned()),
        })
        .unwrap();
    assert_eq!(sum_1h, json!(3));

    let later_memo = Rc::new(RefCell::new(AttemptFactMemo::default()));
    let later_now = jiff::Timestamp::from_millisecond(base_ms + 3_600_000).unwrap();
    let mut later_reader = LaunchFactReader::new(
        scope,
        project_root.clone(),
        later_now,
        Rc::clone(&later_memo),
    )
    .with_machine_host(CountingStartsHost {
        census_reads: Rc::clone(&census_reads),
        starts_reads: Rc::clone(&starts_reads),
        starts: starts.clone(),
    });
    assert_eq!(
        later_reader.read_count("heavy", Some(one_hour)).unwrap(),
        LabelCount {
            external: 1,
            earlier_seats: 0,
        },
        "advancing ctx.now by 1h drops recent-1 from 1h window, leaving only pending-1"
    );

    let override_doc: serde_json::Map<String, Value> =
        serde_json::from_str(r#"{"starts":{"heavy":{"60m":5}}}"#).unwrap();
    let overrides = ContextOverride::parse(&override_doc).unwrap();
    let override_starts_reads = Rc::new(AtomicUsize::new(0));
    let override_memo = Rc::new(RefCell::new(AttemptFactMemo::default()));
    override_memo
        .borrow_mut()
        .record_accepted_labels(&["heavy".to_owned()].into_iter().collect());
    let mut overridden_reader =
        LaunchFactReader::new(scope, project_root, now, Rc::clone(&override_memo))
            .with_machine_host(CountingStartsHost {
                census_reads: Rc::clone(&census_reads),
                starts_reads: Rc::clone(&override_starts_reads),
                starts,
            })
            .with_overrides(Some(&overrides));
    assert_eq!(
        overridden_reader
            .read_count("heavy", Some(one_hour))
            .unwrap(),
        LabelCount {
            external: 5,
            earlier_seats: 1,
        }
    );
    assert_eq!(
        override_starts_reads.load(Ordering::SeqCst),
        0,
        "starts override for key+window must not read live launch_starts"
    );
}

#[test]
fn ctx_agents_demotes_spent_reset_limit_park_without_workspace_record() {
    let dir = tempfile::tempdir().unwrap();
    let project_root = dir.path().join("repo");
    let mw_dir = dir.path().join("mw");
    std::fs::create_dir_all(&project_root).unwrap();
    std::fs::create_dir_all(&mw_dir).unwrap();

    let workspace = dir_workspace(&project_root);
    let mut state = crate::StatePaths::for_project_root_under(&project_root, dir.path()).unwrap();
    state.ensure_dirs().unwrap();
    let runtime = crate::RuntimePaths::for_state_under(&state, dir.path());
    runtime.ensure_dirs().unwrap();
    state.bind_runtime_checkpoint(&runtime);
    assert!(!state.workspace_record.exists());
    assert!(crate::Store::open_existing(state.clone(), runtime.clone()).is_none());

    let machine = MachineConfig::default();
    let now = jiff::Timestamp::now();
    let pane_id: crate::ids::PaneId = "tmux:%7".parse().unwrap();
    let mut pane_ref = crate::pane::PaneRef::from_id(pane_id);
    pane_ref.session_name = workspace.session_name.clone();
    pane_ref.pane_pid = Some(std::process::id());
    pane_ref.title = Some("claude".to_owned());
    pane_ref.command = Some("claude".to_owned());
    pane_ref.cwd = Some(project_root.to_string_lossy().into_owned());

    let mut parked = crate::testkit::agent_state(
        "claude",
        "sess-parked",
        now - jiff::SignedDuration::from_secs(300),
    );
    parked.name = Some("paused-owl".to_owned());
    parked.name_explicit = true;
    parked.status = crate::agents::AgentStatus::Failed;
    parked.turn_started_at = Some(now - jiff::SignedDuration::from_secs(310));
    parked.worktree_path = Some(project_root.to_string_lossy().into_owned());
    parked.pane = Some(pane_ref.clone());
    let mut ctx =
        crate::agents::AgentContext::new("claude", now - jiff::SignedDuration::from_secs(300));
    ctx.turn_error = Some(crate::agents::AgentTurnError {
        ended_turn: true,
        class: crate::agents::TurnErrorClass::PausedRateLimit,
        at: now - jiff::SignedDuration::from_secs(300),
        label: Some("rate limit".to_owned()),
        refill_at: None,
        model: None,
    });
    crate::store::agent_context::write(&runtime, "claude", "sess-parked", &ctx, None, true)
        .unwrap();
    parked.context = Some(ctx);

    let mut snap = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        state.workspace_id.clone(),
        vec![parked],
        now,
    )
    .with_project_root(Some(project_root.clone()));
    snap.agent_panes = vec![crate::store::snapshot::PaneAgent {
        checkout: None,
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        kind_ordinal: None,
        name: Some("paused-owl".to_owned()),
        name_explicit: true,
        profile: None,
        role: None,
        channel: None,
        root_lane: true,
        lane: None,
        agent_id: Some("sess-parked".into()),
        pane_id: pane_ref.pane_id,
        pane_pid: pane_ref.pane_pid,
        worktree_path: Some(project_root.to_string_lossy().into_owned()),
        worktree_branch: None,
    }]
    .into();
    snap.reflects_log = Some(crate::store::event_log::LogExtent {
        generation: 0,
        offset: 0,
    });
    crate::disk::atomic::write_temp_then_rename(&state.latest_snapshot().unwrap(), &snap).unwrap();

    let cache = crate::agents::account::RateLimitsCache {
        refreshed_at_ms: 0,
        entries: [(
            crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude"))
                .into(),
            crate::agents::account::RateLimitCacheEntry {
                limits: crate::agents::AgentRateLimits {
                    windows: vec![crate::agents::RateLimitWindow {
                        used_percentage: Some(100),
                        resets_at: Some(now - jiff::SignedDuration::from_secs(60)),
                        duration_mins: None,
                        ..Default::default()
                    }],
                },
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    crate::disk::atomic::write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(&runtime),
        &cache,
    )
    .unwrap();

    std::fs::write(
        mw_dir.join("check_demoted.js"),
        r#"
        export default function (req, ctx, next) {
            const rows = ctx.agents;
            if (!Array.isArray(rows) || rows.length !== 1) {
                throw new Error("expected 1 agent row, got: " + JSON.stringify(rows));
            }
            if (rows[0].status !== "failed") {
                throw new Error("expected failed status, got: " + JSON.stringify(rows[0]));
            }
            return next(req);
        }
        "#,
    )
    .unwrap();

    let scope = LaunchFactScope {
        runtime: &runtime,
        state: &state,
        workspace: &workspace,
        machine: &machine,
        room_accounts: no_selection(),
    };
    let chain = Chain::load(&mw_dir, &["check_demoted".to_owned()]).unwrap();
    let mut reader = LaunchFactReader::new(
        scope,
        project_root,
        now,
        Rc::new(RefCell::new(AttemptFactMemo::default())),
    );
    let eval = chain.evaluate(
        &SeatRequest::for_profile("claude"),
        &json!({}),
        &mut reader,
        |_| {
            Ok::<_, String>(ResolvedPlan {
                fields: plan_fields_with_posture(Some("ask"), "host"),
                handle: (),
            })
        },
    );
    assert!(
        matches!(eval.outcome, Ok(EvalOutcome::Plan(_))),
        "unexpected eval outcome: {:?}",
        eval.outcome
    );
}
