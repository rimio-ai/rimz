use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::Result;

use super::middleware::{
    self, AttemptFactMemo, AttemptMiddlewareLogger, LaunchCtxInput, LaunchCtxParams,
    LaunchCtxPaths, LaunchFactScope, LaunchOriginContext, SeatCtxBuilder, SeatEvalOutcome,
    SeatTraceEntry,
};
use super::seat_resolver::{
    self, LayoutSeatBase, LayoutSeatContext, LayoutSeatSlot, LayoutSlotSource, ResolveFacts,
    ResolveSeatError, ResolvedSeat, SeatContext, SingleCellParams,
};
use super::start_gate::{self, AttemptError, AttemptStep, GateContext, SystemClock};
use super::{Interaction, Notice, Starter};
use crate::agents::{AgentState, LaunchPreset, PresetField, ProviderLogin};
use crate::config::effective::{LaunchAgents, ProfileScope};
use crate::config::{Isolation, MachineConfig};
use crate::harness::ancestry;
use crate::harness::budget::BudgetSpec;
use crate::harness::middleware::{Chain, PlanFields, RequestField, changed_fields};
use crate::harness::plan::{
    CohortSeed, EmbeddedAdmission, LaunchFinalizeOptions, LaunchFinalizeWarning,
    PermissionModeChoice, ResumeLaunchPosture,
};
use crate::harness::resume::{LaneResumeAction, ResumeOverrides, ResumePosture};
use crate::harness::seat::{LaunchKnobs, LaunchOverrides, SeatRequest, normalized_preset_value};
use crate::harness::spec::AgentCell;
use crate::harness::throttle::{LaunchReservationGuard, LaunchReservationSeat};
use crate::ids::AgentSessionId;

fn settled_worktree_name(project_root: &Path, cwd: &Path) -> Option<String> {
    let lane = crate::worktree::own_lane(project_root, cwd);
    (lane.home() == crate::ids::LaneHome::Worktree).then(|| lane.routing_name().to_string())
}

pub(super) struct OffKernelStart<'a> {
    pub(super) workspace: &'a crate::ResolvedWorkspace,
    pub(super) store: &'a crate::Store,
    pub(super) machine: &'a MachineConfig,
    pub(super) starter: Starter,
    pub(super) workflow_pin: Option<&'a crate::store::workflow_run::Pin>,
    pub(super) loop_task: Option<&'a str>,
    pub(super) has_loop_fire: bool,
    pub(super) caller: Option<&'a AgentState>,
    pub(super) automation_stamped: bool,
    pub(super) skip_capacity: bool,
    pub(super) exclude_launch: Option<&'a AgentSessionId>,
}

impl<'a> OffKernelStart<'a> {
    pub(super) fn human(
        workspace: &'a crate::ResolvedWorkspace,
        store: &'a crate::Store,
        machine: &'a MachineConfig,
        caller: Option<&'a AgentState>,
    ) -> Self {
        Self {
            workspace,
            store,
            machine,
            starter: Starter::Human,
            workflow_pin: None,
            loop_task: None,
            has_loop_fire: false,
            caller,
            automation_stamped: false,
            skip_capacity: false,
            exclude_launch: None,
        }
    }
}

pub(super) enum OffKernelOutcome<T> {
    Ready {
        value: T,
        reservations: Vec<LaunchReservationSeat>,
        limits: Vec<start_gate::SeatLimit>,
    },
    Hold {
        reason: String,
        key: String,
    },
}

pub(super) struct SingleSeatMeta<'a> {
    pub(super) checkout: &'a Path,
    pub(super) team: Option<&'a str>,
    pub(super) role: Option<&'a str>,
    pub(super) prompt: Option<&'a str>,
    pub(super) source: &'a middleware::SeatSourceContext,
}

pub(super) struct OffKernelAttempt<'a> {
    pub(super) chain: Chain,
    pub(super) facts: ResolveFacts,
    pub(super) after_wait: bool,
    start: &'a OffKernelStart<'a>,
    origin: &'a LaunchOriginContext,
    now: jiff::Timestamp,
    fact_memo: Rc<RefCell<AttemptFactMemo>>,
    traces: RefCell<Vec<SeatTraceEntry>>,
}

#[derive(Debug)]
pub(super) struct SingleSeatAccepted<H> {
    pub(super) handle: H,
    pub(super) change_notice: Option<String>,
    pub(super) stamp: Option<Box<crate::agents::MiddlewareStamp>>,
    pub(super) labels: BTreeSet<String>,
    pub(super) seat_id: Option<AgentSessionId>,
}

impl OffKernelAttempt<'_> {
    fn record_trace(
        &self,
        seat: String,
        trace: Option<crate::harness::middleware::EvalTrace>,
    ) -> Option<usize> {
        let trace = trace?;
        let mut traces = self.traces.borrow_mut();
        let index = traces.len();
        traces.push(SeatTraceEntry { seat, trace });
        Some(index)
    }

    fn take_traces(&self) -> Vec<SeatTraceEntry> {
        std::mem::take(&mut *self.traces.borrow_mut())
    }
    pub(super) fn ctx_input(&self, checkout: &Path) -> Result<Option<LaunchCtxInput<'_>>> {
        let worktree_name = settled_worktree_name(&self.start.workspace.project_root, checkout);
        middleware::build_launch_ctx_input(
            &self.chain,
            LaunchCtxParams {
                origin: self.origin,
                caller: self.start.caller,
                paths: LaunchCtxPaths::Settled {
                    checkout,
                    worktree_name: worktree_name.as_deref(),
                },
                facts: LaunchFactScope {
                    runtime: self.start.store.runtime_paths(),
                    state: self.start.store.paths(),
                    workspace: self.start.workspace,
                    machine: self.start.machine,
                    room_accounts: &self.facts.room_accounts,
                },
                fact_memo: Some(Rc::clone(&self.fact_memo)),
                now: self.now,
                context_override: None,
                exclude_launch: self.start.exclude_launch,
            },
        )
    }

    pub(super) fn evaluate_single_seat<H>(
        &self,
        base_request: &SeatRequest,
        meta: &SingleSeatMeta<'_>,
        mut resolve: impl FnMut(
            &SeatRequest,
            &ResolveFacts,
        ) -> std::result::Result<(H, PlanFields), ResolveSeatError>,
    ) -> std::result::Result<OffKernelOutcome<SingleSeatAccepted<H>>, ResolveSeatError> {
        let ctx_input = self
            .ctx_input(meta.checkout)
            .map_err(ResolveSeatError::plain)?;
        let mut builder = ctx_input
            .as_ref()
            .map(|ctx_input| {
                SeatCtxBuilder::new(ctx_input, meta.team, std::slice::from_ref(base_request))
            })
            .transpose()
            .map_err(ResolveSeatError::plain)?;
        let seat_ctx = builder.as_ref().map_or(serde_json::Value::Null, |builder| {
            builder.seat_ctx(0, meta.role, meta.prompt, Some(meta.source))
        });
        let label = middleware::seat_label(0, 1, meta.role, base_request.profile.as_deref());
        let report = middleware::evaluate_seat(
            &self.chain,
            &label,
            base_request,
            &seat_ctx,
            builder.as_mut().map(SeatCtxBuilder::facts_mut),
            |request| resolve(request, &self.facts),
        );
        let trace_index = self.record_trace(label.clone(), report.trace);
        match report.result? {
            SeatEvalOutcome::Hold { reason, key } => Ok(OffKernelOutcome::Hold { reason, key }),
            SeatEvalOutcome::Accepted {
                handle,
                change_notice,
                stamp,
                labels,
                limits,
                ..
            } => {
                let (seat_id, reservation) = start_gate::prepare_seat_reservation(
                    &self.start.workspace.workspace_id,
                    &labels,
                );
                Ok(OffKernelOutcome::Ready {
                    value: SingleSeatAccepted {
                        handle,
                        change_notice,
                        stamp,
                        labels,
                        seat_id,
                    },
                    reservations: reservation.into_iter().collect(),
                    limits: start_gate::seat_limits_from_plan(&label, trace_index, limits),
                })
            }
        }
    }
}

pub(super) fn run_off_kernel_chain<T>(
    start: &OffKernelStart<'_>,
    interaction: &mut dyn Interaction,
    mut evaluate: impl FnMut(
        &OffKernelAttempt<'_>,
    ) -> std::result::Result<OffKernelOutcome<T>, ResolveSeatError>,
) -> Result<(T, Option<LaunchReservationGuard>, bool)> {
    let fire_env = crate::harness::loop_task::read_fire_env();
    let has_loop_fire = start.has_loop_fire || fire_env.is_some();
    let start_class = start_gate::classify_start(
        start.starter,
        start.caller.is_some(),
        has_loop_fire,
        ancestry::workflow_run_env().is_some(),
    );
    let gate_task = start_gate::gate_task(
        start.loop_task,
        start.caller,
        fire_env
            .as_ref()
            .filter(|_| !matches!(start.starter, Starter::Workflow)),
    );
    let gate_ctx = GateContext {
        throttle: &start.machine.throttle,
        root: &start.workspace.project_root,
        task: &gate_task,
        automation_stamped: start.automation_stamped,
        skip_capacity: start.skip_capacity,
    };
    let origin = LaunchOriginContext::resolve(
        start.starter,
        start.workflow_pin,
        start.loop_task,
        fire_env.as_ref(),
        has_loop_fire,
        start.caller.is_some(),
    );
    let mut mw_logger = AttemptMiddlewareLogger::new(
        start.store.paths().workspace_id.clone(),
        start.workspace.project_root.clone(),
        origin.as_str(),
        None,
    );
    let mut attempts = 0usize;
    let (value, admitted) = start_gate::run_attempts(
        start_class,
        &gate_ctx,
        interaction,
        &SystemClock,
        &mut mw_logger,
        |attempt_now, interaction| {
            attempts += 1;
            let chain = middleware::load_launch_chain(&start.machine.middleware)
                .map_err(AttemptError::load)?;
            let facts = ResolveFacts::read(
                start.store.runtime_paths(),
                start.store.paths(),
                &start.workspace.project_root,
                start.machine,
                attempt_now,
            );
            let attempt = OffKernelAttempt {
                chain,
                facts,
                after_wait: attempts > 1,
                start,
                origin: &origin,
                now: attempt_now,
                fact_memo: Rc::new(RefCell::new(AttemptFactMemo::default())),
                traces: RefCell::new(Vec::new()),
            };
            match evaluate(&attempt).map_err(|err| {
                for warning in &err.warnings {
                    let _ = interaction.notice(Notice::LaunchWarning(warning));
                }
                AttemptError::with_traces(err.source, attempt.take_traces())
            })? {
                OffKernelOutcome::Ready {
                    value,
                    reservations,
                    limits,
                } => {
                    let (census, starts) = {
                        let mut memo = attempt.fact_memo.borrow_mut();
                        (memo.take_label_census(), memo.take_launch_starts())
                    };
                    Ok(AttemptStep::Ready {
                        value,
                        admission: None,
                        reservations,
                        limits,
                        exclude_launch: start.exclude_launch.cloned(),
                        census,
                        starts,
                        headroom_hold: None,
                        traces: attempt.take_traces(),
                    })
                }
                OffKernelOutcome::Hold { reason, key } => Ok(AttemptStep::Hold {
                    reason,
                    key,
                    traces: attempt.take_traces(),
                }),
            }
        },
    )?;
    Ok((value, admitted.reservations, attempts > 1))
}

pub struct ResolvedRefillSeat {
    pub cwd: PathBuf,
    pub cell: AgentCell,
    pub login: ProviderLogin,
    pub isolation: Isolation,
}

pub(super) struct ResolvedRefillPass {
    pub(super) seats: Vec<ResolvedSeat>,
    pub(super) change_notices: Vec<String>,
    pub(super) warnings: Vec<LaunchFinalizeWarning>,
}

pub(super) struct RefillTab<'a> {
    pub(super) source: LayoutSlotSource<'a>,
    pub(super) seeds: &'a [CohortSeed],
    pub(super) embedded: EmbeddedAdmission<'a>,
    pub(super) launch_overrides: &'a LaunchOverrides,
    pub(super) resume_overrides: &'a ResumeOverrides<'a>,
    pub(super) budget: Option<BudgetSpec>,
    pub(super) max_turns: Option<u32>,
    pub(super) prompt: Option<&'a str>,
}

pub(super) fn resolve_refill_layout(
    start: &OffKernelStart<'_>,
    effective: &LaunchAgents,
    cwd: &Path,
    tab: &RefillTab<'_>,
    interaction: &mut dyn Interaction,
) -> Result<(ResolvedRefillPass, Option<LaunchReservationGuard>, bool)> {
    run_off_kernel_chain(start, interaction, |attempt| {
        let ctx_input = attempt.ctx_input(cwd).map_err(ResolveSeatError::plain)?;
        evaluate_refill_tab(tab, start.machine, effective, attempt, ctx_input.as_ref())
    })
}

pub fn resolve_lane_fresh_seats(
    workspace: &crate::ResolvedWorkspace,
    store: &crate::Store,
    machine: &MachineConfig,
    caller: Option<&AgentState>,
    action: &mut LaneResumeAction,
    interaction: &mut dyn Interaction,
    mut replan: impl FnMut() -> Result<LaneResumeAction>,
) -> Result<(Vec<ResolvedRefillSeat>, Option<LaunchReservationGuard>)> {
    let start = OffKernelStart::human(workspace, store, machine, caller);
    let no_overrides = LaunchOverrides::default();
    let no_resume_overrides = ResumeOverrides::default();
    loop {
        let LaneResumeAction::RestoreClosed { plan, .. } = &*action else {
            return Ok((Vec::new(), None));
        };
        let tabs = plan.fresh_team_tabs();
        if tabs.is_empty() {
            return Ok((Vec::new(), None));
        }
        let effective = crate::config::effective::load(machine, &workspace.project_root)?;
        let (passes, launch_reservations, waited) =
            run_off_kernel_chain(&start, interaction, |attempt| {
                let mut tab_passes = Vec::with_capacity(tabs.len());
                let mut tab_reservations = Vec::new();
                let mut tab_limits = Vec::new();
                for tab in &tabs {
                    let (teams, embedded) = if tab.is_machine_tier {
                        (&effective.machine_teams, EmbeddedAdmission::Machine)
                    } else {
                        (&effective.teams, EmbeddedAdmission::None)
                    };
                    let ctx_input = attempt
                        .ctx_input(tab.cwd)
                        .map_err(ResolveSeatError::plain)?;
                    let eval_tab = RefillTab {
                        source: LayoutSlotSource {
                            layout: tab.layout,
                            teams,
                            team_name: Some(tab.team),
                            effective_spec: Some(tab.team),
                            scope: ProfileScope::Agents,
                            teams_scene: true,
                        },
                        seeds: tab.seeds,
                        embedded,
                        launch_overrides: &no_overrides,
                        resume_overrides: &no_resume_overrides,
                        budget: None,
                        max_turns: None,
                        prompt: None,
                    };
                    match evaluate_refill_tab(
                        &eval_tab,
                        machine,
                        &effective,
                        attempt,
                        ctx_input.as_ref(),
                    )? {
                        OffKernelOutcome::Ready {
                            value: pass,
                            reservations,
                            limits,
                        } => {
                            tab_passes.push(pass);
                            tab_reservations.extend(reservations);
                            tab_limits.extend(limits);
                        }
                        OffKernelOutcome::Hold { reason, key } => {
                            return Ok(OffKernelOutcome::Hold { reason, key });
                        }
                    }
                }
                Ok(OffKernelOutcome::Ready {
                    value: tab_passes,
                    reservations: tab_reservations,
                    limits: tab_limits,
                })
            })?;
        let cwds: Vec<PathBuf> = tabs.iter().map(|tab| tab.cwd.to_path_buf()).collect();
        if waited {
            let refreshed = replan()?;
            if refreshed != *action {
                drop(launch_reservations);
                *action = refreshed;
                continue;
            }
        }
        let LaneResumeAction::RestoreClosed { plan, .. } = action else {
            return Ok((Vec::new(), None));
        };

        for pass in &passes {
            for notice in &pass.change_notices {
                interaction.notice(Notice::Warning(notice))?;
            }
            for warning in &pass.warnings {
                interaction.notice(Notice::LaunchWarning(warning))?;
            }
        }

        let mut preflight_seats = Vec::new();
        let mut tab_updates = Vec::with_capacity(passes.len());
        for (cwd, pass) in cwds.into_iter().zip(passes) {
            let mut replacements = Vec::with_capacity(pass.seats.len());
            for seat in pass.seats {
                replacements.push((seat.cell.clone(), seat.login.name().clone()));
                preflight_seats.push(ResolvedRefillSeat {
                    cwd: cwd.clone(),
                    cell: seat.cell,
                    login: seat.login,
                    isolation: seat.isolation,
                });
            }
            tab_updates.push(replacements);
        }
        plan.apply_fresh_team_seats(tab_updates)?;

        return Ok((preflight_seats, launch_reservations));
    }
}

fn evaluate_refill_tab(
    tab: &RefillTab<'_>,
    machine: &MachineConfig,
    effective: &LaunchAgents,
    attempt: &OffKernelAttempt<'_>,
    ctx_input: Option<&LaunchCtxInput<'_>>,
) -> std::result::Result<OffKernelOutcome<ResolvedRefillPass>, ResolveSeatError> {
    let facts = &attempt.facts;
    let chain = &attempt.chain;
    let after_wait = attempt.after_wait;
    let layout = tab.source.layout;
    let cohort_cells: Vec<(Option<String>, Option<String>)> = layout
        .agent_cells()
        .map(|cell| (cell.launch.team.clone(), cell.launch.profile.clone()))
        .collect();
    let (slots, _) =
        seat_resolver::extract_layout_seat_slots(&tab.source, effective, &machine.agents.commands);
    let agent_cells: Vec<&AgentCell> = layout.agent_cells().collect();
    let mut fresh_entries: Vec<(usize, &LayoutSeatSlot, &AgentCell, SeatRequest)> = Vec::new();
    for (slot_index, ((slot, cell), seed)) in
        slots.iter().zip(&agent_cells).zip(tab.seeds).enumerate()
    {
        if !matches!(seed, CohortSeed::Fresh) {
            continue;
        }
        let mut base_request =
            crate::harness::resume::refill_seat_request(cell, tab.resume_overrides);
        base_request.profile = Some(slot.base_profile.clone());
        base_request.budget = tab.budget;
        base_request.max_turns = tab.max_turns;
        fresh_entries.push((slot_index, slot, *cell, base_request));
    }
    let fresh_requests: Vec<SeatRequest> = fresh_entries
        .iter()
        .map(|(_, _, _, req)| req.clone())
        .collect();
    let non_empty_prompt = tab.prompt.filter(|prompt| !prompt.trim().is_empty());
    let prompt_seat_index =
        non_empty_prompt.and_then(|_| crate::harness::spec::prompt_leader(layout).ok());
    let mut ctx_builder = if chain.is_empty() {
        None
    } else {
        ctx_input
            .map(|input| SeatCtxBuilder::new(input, tab.source.team_name, &fresh_requests))
            .transpose()
            .map_err(ResolveSeatError::plain)?
    };
    let knobs = LaunchKnobs {
        auto_compact: tab.launch_overrides.preset.auto_compact.clone(),
        system_prompt_file: tab.launch_overrides.preset.system_prompt_file.clone(),
        append_system_prompt_files: tab
            .launch_overrides
            .preset
            .append_system_prompt_files
            .clone(),
        passthrough: tab.launch_overrides.passthrough.clone(),
    };
    let mut seats = Vec::with_capacity(fresh_entries.len());
    let mut change_notices = Vec::new();
    let mut warnings = Vec::new();
    let mut limits = Vec::new();
    let total_fresh = fresh_entries.len();
    for (fresh_index, (slot_index, slot, base_cell, base_request)) in
        fresh_entries.iter().enumerate()
    {
        let role = base_cell.launch.role.as_deref();
        let label = middleware::seat_label(
            fresh_index,
            total_fresh,
            role,
            base_request.profile.as_deref(),
        );
        let seat_ctx = ctx_builder
            .as_ref()
            .map_or(serde_json::Value::Null, |builder| {
                builder.seat_ctx(
                    fresh_index,
                    role,
                    non_empty_prompt.filter(|_| Some(*slot_index) == prompt_seat_index),
                    None,
                )
            });
        let report = middleware::evaluate_seat(
            chain,
            &label,
            base_request,
            &seat_ctx,
            ctx_builder.as_mut().map(SeatCtxBuilder::facts_mut),
            |request| {
                let seat = seat_resolver::resolve_seat(
                    request,
                    SeatContext::Layout(LayoutSeatContext {
                        layout,
                        slot_index: *slot_index,
                        slot,
                        base_request,
                        base_state: LayoutSeatBase::FinalizedRefill { after_wait },
                        cohort_cells: &cohort_cells,
                        team_name: tab.source.team_name,
                        scope: tab.source.scope,
                        knobs: &knobs,
                        preset: &tab.launch_overrides.preset,
                        passthrough: &tab.launch_overrides.passthrough,
                        budget: tab.budget,
                        default_mode: None,
                        disallow_team: false,
                        snapshot: None,
                        lane: None,
                        embedded: tab.embedded,
                        machine,
                        effective,
                    }),
                    facts,
                )?;
                let fields = middleware::build_plan_fields(&seat);
                Ok((seat, fields))
            },
        );
        let trace_index = attempt.record_trace(label.clone(), report.trace);
        let outcome = report.result.map_err(|err| {
            warnings.extend(err.warnings);
            ResolveSeatError {
                source: err.source,
                warnings: std::mem::take(&mut warnings),
            }
        })?;
        match outcome {
            SeatEvalOutcome::Hold { reason, key } => {
                return Ok(OffKernelOutcome::Hold { reason, key });
            }
            SeatEvalOutcome::Accepted {
                handle: mut seat,
                plan_json,
                change_notice,
                stamp,
                labels,
                limits: seat_limits,
                ..
            } => {
                seat.cell.launch.middleware = stamp;
                seat.cell.launch.labels = labels;
                limits.extend(start_gate::seat_limits_from_plan(
                    &label,
                    trace_index,
                    seat_limits,
                ));
                if let Some(builder) = &mut ctx_builder {
                    builder.record_plan(fresh_index, plan_json, &seat.cell.launch.labels);
                }
                if let Some(notice) = change_notice {
                    change_notices.push(notice);
                }
                warnings.extend(seat.warnings.iter().cloned());
                seats.push(seat);
            }
        }
    }
    let reservations = start_gate::prepare_cell_reservations(
        &attempt.start.workspace.workspace_id,
        seats.iter_mut().map(|seat| &mut seat.cell),
    );
    Ok(OffKernelOutcome::Ready {
        value: ResolvedRefillPass {
            seats,
            change_notices,
            warnings,
        },
        reservations,
        limits,
    })
}

struct ForkContext<'a> {
    project_root: &'a Path,
    machine: &'a MachineConfig,
    source: &'a AgentState,
    peers: &'a [AgentState],
    login: &'a ProviderLogin,
    base_request: &'a SeatRequest,
    base_posture: &'a ResumePosture,
    profile_scope: ProfileScope,
}

pub struct ForkEvalOutput {
    pub posture: ResumePosture,
    pub isolation: Isolation,
    pub requested_isolation: Option<Isolation>,
    pub profile: Option<String>,
    pub resume_model_override: bool,
    pub rerouted: bool,
    pub seat_id: Option<AgentSessionId>,
    pub launch_reservations: Option<LaunchReservationGuard>,
}

struct ForkCandidate {
    output: ForkEvalOutput,
    warnings: Vec<LaunchFinalizeWarning>,
}

pub fn evaluate_fork_seat(
    context: &super::LaunchContext,
    source: &AgentState,
    peers: &[AgentState],
    caller: Option<&AgentState>,
    base_request: &SeatRequest,
    base_posture: &ResumePosture,
    interaction: &mut dyn Interaction,
) -> Result<ForkEvalOutput> {
    let workspace = &context.workspace;
    let store = &context.store;
    let machine = context.machine.as_ref();
    let cwd = source
        .worktree_path
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(Path::new)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "agent `{}` has no recorded worktree; start it in a RimZ room before forking",
                source.agent_id
            )
        })?;
    let login = crate::harness::resume::relaunch_login(source, None, true, &machine.accounts)?;
    let start = OffKernelStart::human(workspace, store, machine, caller);
    let source_ctx = middleware::seat_source_context(source, peers);
    let meta = SingleSeatMeta {
        checkout: cwd,
        team: source.team.as_deref(),
        role: source.role.as_deref(),
        prompt: None,
        source: &source_ctx,
    };
    let ctx = ForkContext {
        project_root: &workspace.project_root,
        machine,
        source,
        peers,
        login: &login,
        base_request,
        base_posture,
        profile_scope: ProfileScope::for_launch(source.profile_scope, source.is_launched_child()),
    };
    let (
        SingleSeatAccepted {
            handle: mut candidate,
            change_notice,
            stamp,
            labels,
            seat_id,
        },
        launch_reservations,
        _waited,
    ) = run_off_kernel_chain(&start, interaction, |attempt| {
        attempt.evaluate_single_seat(base_request, &meta, |request, facts| {
            resolve_fork_seat(request, &ctx, facts)
        })
    })?;
    candidate.output.posture.launch.middleware = stamp;
    candidate.output.posture.launch.labels = labels;
    candidate.output.seat_id = seat_id;
    candidate.output.launch_reservations = launch_reservations;
    if let Some(notice) = change_notice {
        interaction.notice(Notice::Warning(&notice))?;
    }
    for warning in &candidate.warnings {
        interaction.notice(Notice::LaunchWarning(warning))?;
    }
    Ok(candidate.output)
}

fn fork_provider_error(expected: &crate::ids::AgentKind, actual: &str) -> ResolveSeatError {
    ResolveSeatError::plain(anyhow::anyhow!(
        "`provider` is fixed on a fork (`{expected}`) and cannot be changed to `{actual}`"
    ))
}

fn apply_fork_non_routing_edits(
    request: &SeatRequest,
    changed: &[RequestField],
    ctx: &ForkContext<'_>,
) -> std::result::Result<(AgentCell, ResumePosture, Vec<LaunchFinalizeWarning>), ResolveSeatError> {
    let crate::harness::spec::Cell::Agent(mut cell) =
        super::swap::restart_cell(ctx.source, ctx.base_posture)
    else {
        return Err(ResolveSeatError::plain(anyhow::anyhow!(
            "fork produced no agent cell"
        )));
    };
    cell.variant = ctx.base_request.harness.and_then(|rt| rt.variant);
    if changed.is_empty() {
        cell.launch.isolation = request.isolation;
        return Ok((cell, ctx.base_posture.clone(), Vec::new()));
    }
    cell.system_prompt_file
        .clone_from(&ctx.base_posture.launch.system_prompt_file);
    cell.append_system_prompt_files
        .clone_from(&ctx.base_posture.launch.append_system_prompt_files);
    let adapter = crate::agents::find_definition(ctx.source.kind.as_str());
    let mode_changed = changed.contains(&RequestField::Mode);
    let effort_changed = changed.contains(&RequestField::Effort);
    let fast_changed = changed.contains(&RequestField::Fast);
    if let Some(adapter) = adapter {
        if mode_changed && request.mode.is_none() {
            adapter.spec().launch.strip_permission_args(&mut cell.args);
            cell.launch.mode = None;
        }
        if effort_changed && normalized_preset_value(request.effort.as_deref()).is_none() {
            if let Some(matcher) = adapter
                .spec()
                .launch
                .preset_arg_matcher(PresetField::Effort)
            {
                matcher.remove_occurrences(&mut cell.args);
            }
            cell.launch.effort = None;
        }
        if fast_changed && request.fast.is_none() {
            adapter.spec().launch.strip_fast_args(&mut cell.args);
            cell.launch.fast = None;
        }
    }
    let edit_preset = LaunchPreset {
        effort: effort_changed
            .then(|| normalized_preset_value(request.effort.as_deref()))
            .flatten(),
        fast: fast_changed.then_some(request.fast).flatten(),
        ..Default::default()
    };
    let mut warnings = Vec::new();
    if let Err(err) = crate::harness::plan::finalize_agent_cell(
        &mut cell,
        LaunchFinalizeOptions {
            smart_compact: None,
            harness: None,
            permission_mode: mode_changed
                .then_some(request.mode)
                .flatten()
                .map(PermissionModeChoice::Explicit),
            isolation: request.isolation,
            preset: &edit_preset,
            passthrough: &[],
            budget: None,
            max_turns: request.max_turns,
            machine_config: Some(ctx.machine),
        },
        true,
        &mut warnings,
    ) {
        warnings.extend_from_slice(err.warnings());
        return Err(ResolveSeatError {
            source: err.into(),
            warnings,
        });
    }
    cell.launch.isolation = request.isolation;
    let posture = ResumePosture {
        launch: ResumeLaunchPosture::from(&cell),
        degraded: ctx.base_posture.degraded.clone(),
    };
    Ok((cell, posture, warnings))
}

fn resolve_fork_seat(
    request: &SeatRequest,
    ctx: &ForkContext<'_>,
    facts: &ResolveFacts,
) -> std::result::Result<(ForkCandidate, PlanFields), ResolveSeatError> {
    if request.account.as_ref() != Some(ctx.login.name()) {
        return Err(seat_resolver::fixed_field_error("account", "a fork"));
    }
    seat_resolver::check_fixed_fields(ctx.base_request, request, None, Some("a fork"))?;
    if let Some(harness) = request.harness
        && harness.kind() != ctx.source.kind.as_str()
    {
        return Err(fork_provider_error(&ctx.source.kind, harness.kind()));
    }
    let changed = changed_fields(ctx.base_request, request);
    let routing_changed = changed.iter().any(|field| {
        matches!(
            field,
            RequestField::Profile | RequestField::Harness | RequestField::Model
        )
    });
    if !routing_changed {
        let (cell, posture, warnings) = apply_fork_non_routing_edits(request, &changed, ctx)?;
        let seat = ResolvedSeat::plain(cell, ctx.login.clone(), None, warnings, ctx.machine, facts);
        let fields = middleware::build_plan_fields(&seat);
        return Ok((
            ForkCandidate {
                output: ForkEvalOutput {
                    posture,
                    isolation: seat.isolation,
                    requested_isolation: request.isolation,
                    profile: ctx.source.profile.clone(),
                    resume_model_override: false,
                    rerouted: false,
                    seat_id: None,
                    launch_reservations: None,
                },
                warnings: seat.warnings,
            },
            fields,
        ));
    }

    let profile_changed = request.profile != ctx.base_request.profile;
    let harness_changed = request.harness != ctx.base_request.harness;
    let model_changed = changed.contains(&RequestField::Model);
    let mut routed_request = request.clone();
    if profile_changed && !model_changed {
        routed_request.model = None;
    }
    let inputs = routed_request.to_seat_inputs();
    if let Some(model) = inputs.overrides.preset.model.as_deref()
        && !crate::agents::runs_other_providers_models(ctx.source.kind.as_str())
        && let Some(owner) = crate::agents::definition_model_kind(model)
        && owner != ctx.source.kind.as_str()
    {
        return Err(fork_provider_error(&ctx.source.kind, owner));
    }
    let effective = crate::config::effective::load(ctx.machine, ctx.project_root)
        .map_err(|source| ResolveSeatError::plain(source.into()))?;
    effective
        .block_set_failure()
        .map_err(|source| ResolveSeatError::plain(source.into()))?;
    let embedded = seat_resolver::source_profile_admission(ctx.source, ctx.peers, &effective);
    let has_model_or_tier =
        inputs.overrides.preset.model.is_some() || inputs.overrides.tier.is_some();
    let selection_harness = if harness_changed {
        if let Some(harness) = routed_request.harness {
            crate::config::HarnessRefusal::check_pin(harness)
                .map_err(|source| ResolveSeatError::plain(source.into()))?;
        }
        routed_request.harness
    } else if has_model_or_tier {
        routed_request.harness
    } else {
        None
    };
    let finalized = seat_resolver::resolve_single_cell(
        &routed_request,
        SingleCellParams {
            scope: ctx.profile_scope,
            embedded,
            selection_harness,
            default_mode: ctx.base_posture.launch.mode,
            check_subagent_spec: true,
            availability: None,
            machine: ctx.machine,
            effective: &effective,
        },
        |cell| {
            if cell.kind != ctx.source.kind {
                return Err(fork_provider_error(&ctx.source.kind, cell.kind.as_str()));
            }
            if !harness_changed
                && let Some(rt) = ctx.base_request.harness
                && rt.variant.is_some()
                && cell.variant.is_none()
            {
                rt.apply_variant_args(&mut cell.args);
                cell.variant = rt.variant;
            }
            Ok(())
        },
    )?;
    let posture = ResumePosture {
        launch: ResumeLaunchPosture::from(&finalized.cell),
        degraded: None,
    };
    let resume_model_override = posture.launch.model != ctx.base_posture.launch.model;
    let seat = ResolvedSeat::plain(
        finalized.cell,
        ctx.login.clone(),
        finalized.team_name,
        finalized.warnings,
        ctx.machine,
        facts,
    );
    let fields = middleware::build_plan_fields(&seat);
    let profile = if profile_changed {
        seat.cell.launch.profile
    } else {
        ctx.source.profile.clone()
    };
    Ok((
        ForkCandidate {
            output: ForkEvalOutput {
                posture,
                isolation: seat.isolation,
                requested_isolation: seat.cell.launch.isolation,
                profile,
                resume_model_override,
                rerouted: true,
                seat_id: None,
                launch_reservations: None,
            },
            warnings: seat.warnings,
        },
        fields,
    ))
}
