use super::Starter;
use super::middleware::{
    self, ContextOverride, LaunchCtxParams, LaunchCtxPaths, LaunchFactScope, LaunchOriginContext,
    MiddlewareError,
};
use super::seat_resolver::{self, LayoutPassOutcome, LayoutPassRequest, ResolveFacts};
use crate::config::effective::ProfileScope;

pub struct ExplainLaunchRequest<'a> {
    pub workspace: &'a crate::ResolvedWorkspace,
    pub runtime: &'a crate::RuntimePaths,
    pub state: &'a crate::StatePaths,
    pub snapshot: Option<&'a crate::store::snapshot::SidebarSnapshot>,
    pub machine: &'a crate::config::MachineConfig,
    pub effective: &'a crate::config::effective::LaunchAgents,
    pub seat: &'a crate::harness::seat::SeatRequest,
    pub knobs: &'a crate::harness::seat::LaunchKnobs,
    pub scope: ProfileScope,
    pub budget: Option<crate::harness::budget::BudgetSpec>,
    pub lane: Option<&'a crate::ids::LaneName>,
    pub embedded: crate::harness::plan::EmbeddedAdmission<'a>,
    pub agents: &'a [crate::agents::AgentState],
    pub context: Option<&'a serde_json::Map<String, serde_json::Value>>,
    pub now: jiff::Timestamp,
}

pub struct ExplainLaunch {
    pub layout: crate::harness::spec::LayoutSpec,
    pub team_name: Option<String>,
    pub inferred_lane: Option<crate::ids::LaneName>,
    pub login: crate::agents::ProviderLogin,
    pub warnings: Vec<crate::harness::plan::LaunchFinalizeWarning>,
    pub trace: Option<crate::harness::middleware::EvalTrace>,
}

#[derive(Debug)]
pub enum ExplainLaunchError {
    InvalidContext(String),
    Failed {
        error: anyhow::Error,
        warnings: Vec<crate::harness::plan::LaunchFinalizeWarning>,
        trace: Option<Box<crate::harness::middleware::EvalTrace>>,
    },
}

impl ExplainLaunchError {
    fn failed(error: impl Into<anyhow::Error>) -> Self {
        Self::Failed {
            error: error.into(),
            warnings: Vec::new(),
            trace: None,
        }
    }
}

pub fn explain_layout_launch(
    request: ExplainLaunchRequest<'_>,
) -> std::result::Result<ExplainLaunch, ExplainLaunchError> {
    request
        .machine
        .require_readable_core_for_launch()
        .map_err(ExplainLaunchError::failed)?;
    let context_override = request
        .context
        .map(ContextOverride::parse)
        .transpose()
        .map_err(ExplainLaunchError::InvalidContext)?;
    if request.scope == ProfileScope::Subagents {
        crate::harness::plan::check_subagent_profile_spec(
            request.effective,
            &request.machine.agents.commands,
            request.seat.profile.as_deref(),
            request.embedded,
        )
        .map_err(ExplainLaunchError::failed)?;
    }
    let chain = middleware::load_launch_chain(&request.machine.middleware)
        .map_err(ExplainLaunchError::failed)?;
    let facts = ResolveFacts::read(
        request.runtime,
        request.state,
        &request.workspace.project_root,
        request.machine,
        request.now,
    );
    let fire_env = crate::harness::loop_task::read_fire_env();
    let has_loop_fire = fire_env.is_some();
    let caller = crate::harness::ancestry::resolve_calling_agent(request.agents).ok();
    let origin = LaunchOriginContext::resolve(
        Starter::Human,
        None,
        None,
        fire_env.as_ref(),
        has_loop_fire,
        caller.is_some(),
    );
    let ctx_now = context_override
        .as_ref()
        .and_then(ContextOverride::now)
        .unwrap_or(request.now);
    let ctx_input = middleware::build_launch_ctx_input(
        &chain,
        LaunchCtxParams {
            origin: &origin,
            caller,
            paths: LaunchCtxPaths::Pending {
                cwd: None,
                workspace: request.workspace,
                worktree_config: &request.machine.agents.worktree,
                worktree_name: None,
            },
            facts: LaunchFactScope {
                runtime: request.runtime,
                state: request.state,
                workspace: request.workspace,
                machine: request.machine,
                room_accounts: &facts.room_accounts,
            },
            fact_memo: None,
            now: ctx_now,
            context_override: context_override.as_ref(),
            exclude_launch: None,
        },
    )
    .map_err(ExplainLaunchError::failed)?;
    let pass_request = LayoutPassRequest {
        seat: request.seat,
        knobs: request.knobs,
        scope: request.scope,
        prompt: None,
        budget: request.budget,
        lane: request.lane,
        enforce_name_cardinality: false,
        embedded: request.embedded,
        teams_scene: false,
        one_seat: false,
        single_agent_only: true,
        call: None,
        leader_default_mode: None,
        disallow_team: false,
        cohort_probe: None,
    };
    match seat_resolver::resolve_layout_pass_with_chain(
        &pass_request,
        request.snapshot,
        request.machine,
        request.effective,
        &facts,
        &chain,
        ctx_input.as_ref(),
    ) {
        Ok(LayoutPassOutcome::Ready(pass)) => {
            let seat = pass
                .seats
                .into_iter()
                .next()
                .expect("single_agent_only guarantees one resolved seat");
            let trace = pass.traces.into_iter().next().map(|entry| entry.trace);
            Ok(ExplainLaunch {
                layout: pass.layout,
                team_name: pass.team_name,
                inferred_lane: pass.inferred_lane,
                login: seat.login,
                warnings: pass.warnings,
                trace,
            })
        }
        Ok(LayoutPassOutcome::Hold {
            reason,
            key,
            traces,
            ..
        }) => {
            let trace = traces.into_iter().next().map(|entry| Box::new(entry.trace));
            Err(ExplainLaunchError::Failed {
                error: anyhow::Error::new(MiddlewareError::Hold { reason, key }),
                warnings: Vec::new(),
                trace,
            })
        }
        Err(err) => {
            let trace = err
                .traces
                .into_iter()
                .next()
                .map(|entry| Box::new(entry.trace));
            Err(ExplainLaunchError::Failed {
                error: err.error.source,
                warnings: err.error.warnings,
                trace,
            })
        }
    }
}
