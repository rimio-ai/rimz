use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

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
pub enum MiddlewareError {
    Reject {
        file: PathBuf,
        seat: String,
        reason: String,
        fixes: Vec<String>,
    },
    Hold {
        reason: String,
        key: String,
    },
    HoldTimeout {
        waited: Duration,
        hold: String,
        key: String,
    },
    Chain(ChainError),
    Refusal {
        source: anyhow::Error,
        changes: Vec<MiddlewareChange>,
    },
}

impl MiddlewareError {
    pub fn refusal(source: anyhow::Error, changes: Vec<MiddlewareChange>) -> Self {
        Self::Refusal { source, changes }
    }

    pub fn is_refusal(&self) -> bool {
        matches!(self, Self::Refusal { .. })
    }
}

pub fn is_launch_refusal_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<MiddlewareError>(),
            Some(
                MiddlewareError::Reject { .. }
                    | MiddlewareError::HoldTimeout { .. }
                    | MiddlewareError::Chain(_)
                    | MiddlewareError::Refusal { .. }
            )
        ) || matches!(
            cause.downcast_ref::<crate::config::ConfigErr>(),
            Some(crate::config::ConfigErr::UnreadableCore {
                action: crate::config::ConfigErr::LAUNCH_ACTION,
                ..
            })
        )
    })
}

impl fmt::Display for MiddlewareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reject {
                file,
                seat,
                reason,
                fixes,
            } => {
                write!(f, "middleware {} rejected {seat}: {reason}", file.display())?;
                for fix in fixes {
                    f.write_str("\n")?;
                    f.write_str(fix)?;
                }
                Ok(())
            }
            Self::Hold { reason, .. } => f.write_str(reason),
            Self::HoldTimeout { waited, hold, .. } => write!(
                f,
                "start held for {}: {hold}",
                crate::utils::time::format_duration_compact(*waited)
            ),
            Self::Chain(err) => err.fmt(f),
            Self::Refusal { changes, .. } => {
                f.write_str("after middleware ")?;
                for (index, change) in changes.iter().enumerate() {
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
    }
}

impl std::error::Error for MiddlewareError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Chain(err) => err.source(),
            Self::Refusal { source, .. } => Some(source.as_ref()),
            Self::Reject { .. } | Self::Hold { .. } | Self::HoldTimeout { .. } => None,
        }
    }
}

pub(super) fn load_launch_chain(
    config: &MiddlewareConfig,
) -> std::result::Result<Chain, MiddlewareError> {
    if config.launch.is_empty() {
        return Ok(Chain::empty());
    }
    Chain::load(&crate::disk::paths::middleware_dir(), &config.launch)
        .map_err(MiddlewareError::Chain)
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SeatSourceContext {
    address: String,
    kind: String,
    account: String,
    profile: Option<String>,
}

pub(super) fn seat_source_context(agent: &AgentState, peers: &[AgentState]) -> SeatSourceContext {
    let peer_refs: Vec<&AgentState> = peers
        .iter()
        .filter(|peer| !peer.is_provider_subagent())
        .collect();
    SeatSourceContext {
        address: crate::address::agent_handle(agent, &peer_refs, true),
        kind: agent.kind.to_string(),
        account: agent.login.clone().unwrap_or_default().to_string(),
        profile: agent
            .profile
            .as_deref()
            .map(crate::config::public_profile_name)
            .map(str::to_owned),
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

pub(super) enum LaunchCtxPaths<'a> {
    Pending {
        cwd: Option<&'a Path>,
        workspace: &'a crate::ResolvedWorkspace,
        worktree_config: &'a WorktreeConfig,
        worktree_name: Option<&'a str>,
    },
    Settled {
        checkout: &'a Path,
        worktree_name: Option<&'a str>,
    },
}

pub(super) struct LaunchCtxParams<'a> {
    pub(super) starter: Starter,
    pub(super) workflow_pin: Option<&'a crate::store::workflow_run::Pin>,
    pub(super) loop_task: Option<&'a str>,
    pub(super) fire_env: Option<&'a crate::harness::loop_task::FireEnv>,
    pub(super) has_loop_fire: bool,
    pub(super) caller: Option<&'a AgentState>,
    pub(super) paths: LaunchCtxPaths<'a>,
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
    let (cwd, checkout, worktree) = match params.paths {
        LaunchCtxPaths::Pending {
            cwd,
            workspace,
            worktree_config,
            worktree_name,
        } => launch_paths(cwd, workspace, worktree_config, worktree_name)?,
        LaunchCtxPaths::Settled {
            checkout,
            worktree_name,
        } => {
            let checkout =
                std::fs::canonicalize(checkout).unwrap_or_else(|_| checkout.to_path_buf());
            let worktree = worktree_name.map(str::to_owned).or_else(|| {
                crate::worktree::read_marker_for_worktree(&checkout)
                    .ok()
                    .flatten()
                    .map(|marker| marker.name)
            });
            (checkout.clone(), checkout, worktree)
        }
    };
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

    pub(super) fn seat_ctx(
        &self,
        index: usize,
        role: Option<&str>,
        prompt: Option<&str>,
        source: Option<&SeatSourceContext>,
    ) -> Value {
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
                "source": source.map(|source| json!({
                    "address": source.address,
                    "kind": source.kind,
                    "account": source.account,
                    "profile": source.profile,
                })),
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
    anyhow::Error::new(MiddlewareError::Reject {
        file: reject.file.clone(),
        seat: seat.to_owned(),
        reason: reject.reason.clone(),
        fixes: reject.fixes.clone(),
    })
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
        anyhow::Error::new(MiddlewareError::refusal(source, changes))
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
        key: String,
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
        .map_err(|err| ResolveSeatError::plain(anyhow::Error::new(MiddlewareError::Chain(err))))?;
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
            key: hold.key,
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
mod tests;
