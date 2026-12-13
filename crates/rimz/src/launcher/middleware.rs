use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Value, json};

use super::Starter;
use super::seat_resolver::{
    AccountUnknownReason, ResolveSeatError, ResolvedSeat, SeatReadinessStatus,
};
use crate::agents::{AgentState, TierSkipReason};
use crate::config::tiers::TierWalkPass;
use crate::config::{MiddlewareConfig, WorktreeConfig};
use crate::harness::ancestry;
use crate::harness::middleware::{
    Chain, ChainError, EvalOutcome, HoldOutcome, MiddlewareChange, PlanFields, PlanPass,
    PlanPassReason, PlanReadiness, PlanUnavailableReason, PlanUnknownReason, RejectOutcome,
    RequestField, ResolvedPlan, changed_fields,
};
use crate::harness::seat::SeatRequest;

#[derive(Debug)]
pub struct MiddlewareRefusal {
    source: anyhow::Error,
    changes: Vec<MiddlewareChange>,
}

impl MiddlewareRefusal {
    pub fn new(source: anyhow::Error, changes: Vec<MiddlewareChange>) -> Self {
        Self { source, changes }
    }
}

impl fmt::Display for MiddlewareRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("after middleware ")?;
        for (index, change) in self.changes.iter().enumerate() {
            if index > 0 {
                f.write_str("; ")?;
            }
            write!(f, "{} changed ", change.file.display())?;
            for (field_index, field) in change.fields.iter().enumerate() {
                if field_index > 0 {
                    f.write_str(", ")?;
                }
                write!(f, "{field}")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for MiddlewareRefusal {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

pub(super) fn load_launch_chain(
    config: &MiddlewareConfig,
) -> std::result::Result<Chain, ChainError> {
    if config.launch.is_empty() {
        return Ok(Chain::empty());
    }
    Chain::load(&crate::disk::paths::middleware_dir(), &config.launch)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaunchOrigin {
    Typed,
    Agent,
    Loop,
    Workflow,
}

impl LaunchOrigin {
    fn resolve(starter: Starter, has_workflow: bool, has_loop: bool, has_caller: bool) -> Self {
        if matches!(starter, Starter::Workflow) || has_workflow {
            Self::Workflow
        } else if has_loop {
            Self::Loop
        } else if matches!(starter, Starter::Agent) || has_caller {
            Self::Agent
        } else {
            Self::Typed
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Typed => "typed",
            Self::Agent => "agent",
            Self::Loop => "loop",
            Self::Workflow => "workflow",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkflowContext {
    run: String,
    step: Option<String>,
}

fn resolve_workflow_context(
    pin: Option<&crate::store::workflow_run::Pin>,
) -> Option<WorkflowContext> {
    resolve_workflow_context_with_env(
        pin,
        ancestry::workflow_run_env(),
        crate::utils::env::var("RIMZ_WORKFLOW_STEP").ok(),
    )
}

fn resolve_workflow_context_with_env(
    pin: Option<&crate::store::workflow_run::Pin>,
    env_run: Option<String>,
    env_step: Option<String>,
) -> Option<WorkflowContext> {
    if let Some(pin) = pin {
        return Some(WorkflowContext {
            run: pin.run.to_string(),
            step: Some(format!("{}.{}", pin.step, pin.attempt)),
        });
    }
    let run = env_run?;
    let step = env_step
        .map(|raw| raw.trim().to_owned())
        .filter(|value| !value.is_empty());
    Some(WorkflowContext { run, step })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CallerContext {
    profile: Option<String>,
    kind: String,
    account: String,
    mode: Option<String>,
    isolation: Option<String>,
}

fn caller_context(agent: &AgentState) -> CallerContext {
    CallerContext {
        profile: agent
            .profile
            .as_deref()
            .map(crate::config::public_profile_name)
            .map(str::to_owned),
        kind: agent.kind.to_string(),
        account: agent.login.clone().unwrap_or_default().to_string(),
        mode: agent.mode.map(|mode| mode.to_string()),
        isolation: agent
            .effective_isolation
            .or(agent.isolation)
            .map(|isolation| isolation.to_string()),
    }
}

fn launch_paths(
    cwd: Option<&Path>,
    workspace: &crate::ResolvedWorkspace,
    worktree_config: &WorktreeConfig,
    worktree_name: Option<&str>,
) -> Result<(PathBuf, PathBuf, Option<String>)> {
    let checkout = if let Some(worktree) =
        super::existing_launch_worktree(workspace, worktree_config, worktree_name)?
    {
        std::fs::canonicalize(&worktree.worktree_root).unwrap_or(worktree.worktree_root)
    } else if let Some(name) = worktree_name {
        super::reconcile::cohort_worktree_path(workspace, worktree_config, name)?
    } else if workspace.worktree_root.is_dir() {
        workspace.worktree_root.clone()
    } else {
        workspace.project_root.clone()
    };
    let launch_cwd = cwd
        .map(Path::to_path_buf)
        .unwrap_or_else(|| checkout.clone());
    Ok((launch_cwd, checkout, worktree_name.map(str::to_owned)))
}

pub(super) struct LaunchCtxParams<'a> {
    pub(super) starter: Starter,
    pub(super) workflow_pin: Option<&'a crate::store::workflow_run::Pin>,
    pub(super) loop_task: Option<&'a str>,
    pub(super) fire_env: Option<&'a crate::harness::loop_task::FireEnv>,
    pub(super) has_loop_fire: bool,
    pub(super) caller: Option<&'a AgentState>,
    pub(super) cwd: Option<&'a Path>,
    pub(super) workspace: &'a crate::ResolvedWorkspace,
    pub(super) worktree_config: &'a WorktreeConfig,
    pub(super) worktree_name: Option<&'a str>,
    pub(super) now: jiff::Timestamp,
}

pub(super) struct LaunchCtxInput {
    origin: LaunchOrigin,
    loop_task: Option<String>,
    workflow: Option<WorkflowContext>,
    caller: Option<CallerContext>,
    cwd: PathBuf,
    checkout: PathBuf,
    worktree: Option<String>,
    now: jiff::Timestamp,
}

pub(super) fn build_launch_ctx_input(
    chain: &Chain,
    params: LaunchCtxParams<'_>,
) -> Result<Option<LaunchCtxInput>> {
    if chain.is_empty() {
        return Ok(None);
    }
    let workflow = resolve_workflow_context(params.workflow_pin);
    let loop_task = params
        .loop_task
        .or_else(|| params.fire_env.map(|fire| fire.task.as_str()))
        .map(str::to_owned);
    let origin = LaunchOrigin::resolve(
        params.starter,
        workflow.is_some(),
        params.has_loop_fire || loop_task.is_some(),
        params.caller.is_some(),
    );
    let caller = params.caller.map(caller_context);
    let (cwd, checkout, worktree) = launch_paths(
        params.cwd,
        params.workspace,
        params.worktree_config,
        params.worktree_name,
    )?;
    Ok(Some(LaunchCtxInput {
        origin,
        loop_task,
        workflow,
        caller,
        cwd,
        checkout,
        worktree,
        now: params.now,
    }))
}

pub(super) struct SeatCtxBuilder<'a> {
    input: &'a LaunchCtxInput,
    team: Option<String>,
    seats: Vec<(Value, Value)>,
}

impl<'a> SeatCtxBuilder<'a> {
    pub(super) fn new(
        input: &'a LaunchCtxInput,
        team: Option<&str>,
        base_requests: &[SeatRequest],
    ) -> Result<Self> {
        let mut seats = Vec::with_capacity(base_requests.len());
        for request in base_requests {
            seats.push((serde_json::to_value(request)?, Value::Null));
        }
        Ok(Self {
            input,
            team: team.map(str::to_owned),
            seats,
        })
    }

    pub(super) fn record_plan(&mut self, index: usize, plan: Value) {
        if let Some(entry) = self.seats.get_mut(index) {
            entry.1 = plan;
        }
    }

    pub(super) fn seat_ctx(&self, index: usize, role: Option<&str>, prompt: Option<&str>) -> Value {
        let seats: Vec<Value> = self
            .seats
            .iter()
            .map(|(request, plan)| json!({ "request": request, "plan": plan }))
            .collect();
        json!({
            "origin": self.input.origin.as_str(),
            "loop": self.input.loop_task.as_deref().map(|task| json!({ "task": task })),
            "workflow": self.input.workflow.as_ref().map(|workflow| json!({
                "run": workflow.run,
                "step": workflow.step,
            })),
            "caller": self.input.caller.as_ref().map(|caller| json!({
                "profile": caller.profile,
                "kind": caller.kind,
                "account": caller.account,
                "mode": caller.mode,
                "isolation": caller.isolation,
            })),
            "launch": {
                "cwd": self.input.cwd.display().to_string(),
                "checkout": self.input.checkout.display().to_string(),
                "worktree": self.input.worktree,
                "team": self.team,
                "seats": seats,
            },
            "seat": {
                "index": index,
                "role": role,
                "prompt": prompt,
            },
            "now": self.input.now.to_string(),
        })
    }
}

pub(super) fn build_plan_fields(seat: &ResolvedSeat) -> PlanFields {
    let harness = seat
        .cell
        .launch
        .record
        .as_ref()
        .and_then(|record| record.harness.clone())
        .or_else(|| seat.cell.variant.map(|variant| variant.name.to_owned()))
        .unwrap_or_else(|| seat.cell.kind.to_string());
    let tier = seat
        .cell
        .launch
        .tier
        .as_ref()
        .map(|stamp| stamp.used_tier.unwrap_or(stamp.tier).to_string());
    let readiness = match &seat.readiness.status {
        SeatReadinessStatus::Yes => PlanReadiness::Yes,
        SeatReadinessStatus::No(reason) => PlanReadiness::No(plan_unavailable_reason(reason)),
        SeatReadinessStatus::Unknown(reason) => PlanReadiness::Unknown(plan_unknown_reason(reason)),
    };
    let passes = seat
        .cell
        .tier_passes
        .iter()
        .map(|pass| match pass {
            TierWalkPass::Unavailable { model, reason } => PlanPass {
                model: model.clone(),
                reason: PlanPassReason::Unavailable(plan_unavailable_reason(reason)),
            },
            TierWalkPass::Unbuildable { model, error } => PlanPass {
                model: model.clone(),
                reason: PlanPassReason::Unbuildable {
                    error: error.clone(),
                },
            },
        })
        .collect();
    PlanFields {
        kind: seat.cell.kind.to_string(),
        harness,
        model: seat.cell.launch.model.clone(),
        tier,
        account: seat.login.name().to_string(),
        mode: seat.cell.launch.mode.map(|mode| mode.to_string()),
        isolation: seat.isolation.to_string(),
        budget: seat.cell.launch.budget.clone(),
        readiness,
        passes,
        read_at: seat.readiness.checked_at.map(|ts| ts.to_string()),
    }
}

fn plan_unavailable_reason(reason: &TierSkipReason) -> PlanUnavailableReason {
    match reason {
        TierSkipReason::LoggedOut => PlanUnavailableReason::LoggedOut,
        TierSkipReason::Exhausted { .. } => PlanUnavailableReason::Exhausted,
        TierSkipReason::DailyCap { .. } => PlanUnavailableReason::DailyCap,
    }
}

fn plan_unknown_reason(reason: &AccountUnknownReason) -> PlanUnknownReason {
    match reason {
        AccountUnknownReason::NoRecord => PlanUnknownReason::NoRecord,
        AccountUnknownReason::AmbiguousLogin => PlanUnknownReason::AmbiguousLogin,
        AccountUnknownReason::StaleProbe => PlanUnknownReason::StaleProbe,
        AccountUnknownReason::FailedProbe => PlanUnknownReason::FailedProbe,
        AccountUnknownReason::CacheMissing => PlanUnknownReason::CacheMissing,
        AccountUnknownReason::CacheUnreadable(_) => PlanUnknownReason::CacheUnreadable,
        AccountUnknownReason::CacheCorrupt(_) => PlanUnknownReason::CacheCorrupt,
    }
}

pub(super) fn seat_label(
    index: usize,
    total: usize,
    role: Option<&str>,
    base_profile: Option<&str>,
) -> String {
    let display = base_profile
        .map(crate::config::public_profile_name)
        .filter(|name| !name.is_empty())
        .or(role);
    if total <= 1 {
        return display.unwrap_or("seat").to_owned();
    }
    match display {
        Some(name) => format!("seat {index} ({name})"),
        None => format!("seat {index}"),
    }
}

pub(super) fn format_change_notice(
    seat: &str,
    before: &SeatRequest,
    after: &SeatRequest,
    base_plan: Option<&PlanFields>,
    accepted_plan: &PlanFields,
) -> Option<String> {
    let fields = changed_fields(before, after);
    if fields.is_empty() {
        return None;
    }
    let has_mode = fields.contains(&RequestField::Mode);
    let has_isolation = fields.contains(&RequestField::Isolation);
    let routing_changed = fields.iter().copied().any(is_routing_field);
    let mut changes: Vec<String> = fields
        .into_iter()
        .map(|field| {
            format!(
                "{field} {} -> {}",
                format_request_field(before, field),
                format_request_field(after, field)
            )
        })
        .collect();
    match base_plan {
        Some(base) => {
            if !has_mode && base.mode != accepted_plan.mode {
                changes.push(format!(
                    "mode {} -> {}",
                    format_effective_mode(base),
                    format_effective_mode(accepted_plan)
                ));
            }
            if !has_isolation && base.isolation != accepted_plan.isolation {
                changes.push(format!(
                    "isolation {} -> {}",
                    base.isolation, accepted_plan.isolation
                ));
            }
        }
        None if routing_changed => {
            if !has_mode {
                changes.push(format!("mode {}", format_effective_mode(accepted_plan)));
            }
            if !has_isolation {
                changes.push(format!("isolation {}", accepted_plan.isolation));
            }
        }
        None => {}
    }
    Some(format!(
        "rimz: middleware changed {seat}: {}",
        changes.join(", ")
    ))
}

fn is_routing_field(field: RequestField) -> bool {
    matches!(
        field,
        RequestField::Profile
            | RequestField::Harness
            | RequestField::Model
            | RequestField::Effort
            | RequestField::Account
            | RequestField::Fast
    )
}

fn format_effective_mode(plan: &PlanFields) -> &str {
    plan.mode.as_deref().unwrap_or("unset")
}

fn format_request_field(request: &SeatRequest, field: RequestField) -> String {
    match field {
        RequestField::Profile => format_opt_str(request.profile.as_deref()),
        RequestField::Harness => request
            .harness
            .map(|rt| rt.name().to_owned())
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::Model => format_opt_str(request.model.as_deref()),
        RequestField::Effort => format_opt_str(request.effort.as_deref()),
        RequestField::Account => request
            .account
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::Mode => request
            .mode
            .map(|mode| mode.to_string())
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::Isolation => request
            .isolation
            .map(|isolation| isolation.to_string())
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::Budget => request
            .budget
            .map(|budget| budget.to_string())
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::Timeout => request
            .timeout
            .map(crate::utils::time::format_duration_compact)
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::MaxTurns => request
            .max_turns
            .map(|turns| turns.to_string())
            .unwrap_or_else(|| "unset".to_owned()),
        RequestField::Fast => request
            .fast
            .map(|fast| fast.to_string())
            .unwrap_or_else(|| "unset".to_owned()),
    }
}

fn format_opt_str(value: Option<&str>) -> String {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("unset")
        .to_owned()
}

pub(super) fn reject_error(seat: &str, reject: &RejectOutcome) -> anyhow::Error {
    let mut message = format!(
        "middleware {} rejected {seat}: {}",
        reject.file.display(),
        reject.reason
    );
    for fix in &reject.fixes {
        message.push('\n');
        message.push_str(fix);
    }
    anyhow::anyhow!("{message}")
}

pub(super) fn hold_reason(seat: &str, hold: &HoldOutcome) -> String {
    format!(
        "middleware {} held {seat}: {}",
        hold.file.display(),
        hold.reason
    )
}

pub(super) fn refusal_error(
    source: anyhow::Error,
    changes: Vec<MiddlewareChange>,
) -> anyhow::Error {
    if changes.is_empty() {
        source
    } else {
        anyhow::Error::new(MiddlewareRefusal::new(source, changes))
    }
}

pub(super) enum SeatEvalOutcome<H> {
    Accepted {
        handle: H,
        request: SeatRequest,
        plan_json: Value,
        change_notice: Option<String>,
    },
    Hold {
        reason: String,
    },
}

pub(super) fn evaluate_seat<H, F>(
    chain: &Chain,
    seat: &str,
    base: &SeatRequest,
    ctx: &Value,
    mut resolve: F,
) -> std::result::Result<SeatEvalOutcome<H>, ResolveSeatError>
where
    F: FnMut(&SeatRequest) -> std::result::Result<(H, PlanFields), ResolveSeatError>,
{
    if chain.is_empty() {
        let (handle, _) = resolve(base)?;
        return Ok(SeatEvalOutcome::Accepted {
            handle,
            request: base.clone(),
            plan_json: Value::Null,
            change_notice: None,
        });
    }
    let mut base_fields: Option<PlanFields> = None;
    let outcome = chain
        .evaluate(base, ctx, |request| {
            let (handle, fields) = resolve(request)?;
            if base_fields.is_none() && changed_fields(base, request).is_empty() {
                base_fields = Some(fields.clone());
            }
            Ok(ResolvedPlan { fields, handle })
        })
        .map_err(|err| ResolveSeatError::plain(anyhow::Error::new(err)))?;
    match outcome {
        EvalOutcome::Plan(accepted) => {
            let plan_json = accepted
                .plan_json()
                .map_err(|err| ResolveSeatError::plain(anyhow::anyhow!("{err}")))?;
            let change_notice = format_change_notice(
                seat,
                base,
                &accepted.request,
                base_fields.as_ref(),
                &accepted.fields,
            );
            Ok(SeatEvalOutcome::Accepted {
                handle: accepted.handle,
                request: accepted.request,
                plan_json,
                change_notice,
            })
        }
        EvalOutcome::Reject(reject) => Err(ResolveSeatError::plain(reject_error(seat, &reject))),
        EvalOutcome::Hold(hold) => Ok(SeatEvalOutcome::Hold {
            reason: hold_reason(seat, &hold),
        }),
        EvalOutcome::Refusal(refusal) => {
            let ResolveSeatError { source, warnings } = refusal.error;
            let unchanged = refusal.changes.is_empty();
            Err(ResolveSeatError {
                source: refusal_error(source, refusal.changes),
                warnings: if unchanged { warnings } else { Vec::new() },
            })
        }
    }
}

#[cfg(test)]
mod tests {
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
        assert_eq!(
            reject_error("claude", &reject).to_string(),
            "middleware /mw/gate.js rejected claude: denied\nfix one\nfix two"
        );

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

        let harness_refusal = crate::config::HarnessRefusal::NoModelSupport {
            harness: crate::agents::find_runtime("droid").unwrap(),
        };
        let unchanged = refusal_error(anyhow::Error::from(harness_refusal.clone()), Vec::new());
        assert!(
            unchanged
                .downcast_ref::<crate::config::HarnessRefusal>()
                .is_some()
        );
        assert!(
            !unchanged
                .chain()
                .any(|cause| cause.is::<MiddlewareRefusal>())
        );

        let attributed = refusal_error(
            anyhow::Error::from(harness_refusal.clone()),
            vec![MiddlewareChange {
                stem: "pin".to_owned(),
                file: PathBuf::from("/mw/pin.js"),
                fields: vec![RequestField::Harness],
            }],
        );
        assert!(
            attributed
                .chain()
                .any(|cause| cause.is::<MiddlewareRefusal>())
        );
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
        let ctx0 = builder.seat_ctx(0, Some("lead"), Some("do work"));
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
        assert_eq!(ctx0["now"], "2023-11-14T22:13:20Z");

        builder.record_plan(0, serde_json::json!({ "kind": "claude" }));
        let ctx1 = builder.seat_ctx(1, Some("worker"), None);
        assert_eq!(ctx1["launch"]["seats"][0]["plan"]["kind"], "claude");
        assert!(ctx1["launch"]["seats"][1]["plan"].is_null());
        assert_eq!(ctx1["seat"]["index"], 1);
        assert_eq!(ctx1["seat"]["role"], "worker");
        assert!(ctx1["seat"]["prompt"].is_null());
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
            cwd: None,
            workspace: &workspace,
            worktree_config: &worktree_config,
            worktree_name,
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
        let resolve =
            |req: &SeatRequest| -> std::result::Result<((), PlanFields), ResolveSeatError> {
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
            Some(
                "rimz: middleware changed safe: profile safe -> fast_yolo, mode yolo, isolation host"
            )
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
        let (launch_cwd, checkout, wt) =
            launch_paths(None, &workspace, &cfg, Some("new-wt")).unwrap();
        assert_eq!(checkout, expected);
        assert_eq!(launch_cwd, expected);
        assert_eq!(wt.as_deref(), Some("new-wt"));
    }
}
